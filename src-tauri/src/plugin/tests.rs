//! 插件服务的单元测试：安装、启停、移除、重载、投影与插件配置读写。

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    PLACED_CONFIG, PLACED_MANIFEST, PLACED_WASM, PlacedPlugin, PluginConfig, PluginOutcome,
    PluginRecord, PluginState, ProjectionStatus, apply_summary, builtin,
    manifest::parse_count,
    projection::project_files,
    secrets::ResolvedSecrets,
    source::is_https_url,
    testutil::{
        LockProbeFetcher, MemoryStore, StubFetcher, fetcher_service, manifest_json, snapshot,
        store_at, store_with_secrets, stub_service, test_service,
    },
};
use crate::{
    config::PluginEntry,
    errors::{SecretCause, SecretError},
    paths::Paths,
    provider::Provider,
    secret::{MemorySecrets, SecretOp, SecretRef, SecretStore, SecretText},
    testutil::temp_home,
    variables::Variables,
};

const MANIFEST_URL: &str = "https://example.com/releases/download/v1/manifest.json";
const WASM_URL: &str = "https://example.com/releases/download/v1/plugin.wasm";

/// 按 id 取配置条目：内置插件已不止一个，固定的下标不再可用。
fn plugin_entry<'a>(plugins: &'a [PluginEntry], id: &str) -> &'a PluginEntry {
    plugins
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("配置条目「{id}」不存在"))
}

fn plugin_record<'a>(records: &'a [PluginRecord], id: &str) -> &'a PluginRecord {
    records
        .iter()
        .find(|record| record.id == id)
        .unwrap_or_else(|| panic!("插件「{id}」不在列表中"))
}

fn plugin_outcome<'a>(outcomes: &'a [PluginOutcome], id: &str) -> &'a PluginOutcome {
    outcomes
        .iter()
        .find(|outcome| outcome.id == id)
        .unwrap_or_else(|| panic!("插件「{id}」没有投影报告"))
}

/// https 来源的替身：manifest 的 entry 指向 Release 资产，产物用内置 pi wasm 充当
/// （内置 pi 即一份符合 WIT 合同的真实组件）。
fn https_stub(id: &str) -> StubFetcher {
    let fetcher = StubFetcher::new();
    fetcher.serve(
        MANIFEST_URL,
        manifest_json(id, &format!("$HOME/.{id}"), WASM_URL),
    );
    fetcher.serve(WASM_URL, builtin::PI_WASM.to_vec());
    fetcher
}

/// 本机插件项目目录的测试替身：写入 manifest.json 与 entry 指向的产物。
fn source_dir(id: &str, entry: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("manifest.json");
    fs::write(&manifest, manifest_json(id, &format!("$HOME/.{id}"), entry)).unwrap();
    if !is_https_url(entry) {
        let artifact = dir.path().join(entry);
        fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        fs::write(&artifact, builtin::PI_WASM).unwrap();
    }
    (dir, manifest)
}

#[test]
fn add_https_plugin_writes_entry_places_files_and_loads() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));
    let maestro_paths = Paths::get();

    service.add_plugin(&store, MANIFEST_URL).unwrap();

    // 条目：id 在安装成功后落盘，是来源到落位目录的唯一映射（见 ADR 0006）。
    let plugins = snapshot(&store).plugins;
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].source, MANIFEST_URL);
    assert_eq!(plugins[0].id, "pi2");
    assert!(plugins[0].enabled);

    // 落位目录：manifest 原样保留上游内容（entry 仍是回源地址）+ 固定名 wasm。
    let dir = maestro_paths.plugin_dir("pi2");
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi2", WASM_URL)
    );
    assert_eq!(
        fs::read(dir.join(PLACED_WASM)).unwrap(),
        builtin::PI_WASM.to_vec()
    );

    let views = service.list(&store).unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].error, None, "{:?}", views[0].error);
    assert_eq!(views[0].id, "pi2");
    assert!(!views[0].builtin, "https 来源可重新加载、可移除");
    let config_dir = views[0].config_dir.as_ref().unwrap();
    assert!(
        config_dir.is_absolute() && config_dir.ends_with(".pi2"),
        "config_dir 已解析为宿主内的绝对路径：{}",
        config_dir.display()
    );
}

#[test]
fn add_file_plugin_reads_manifest_and_entry_from_the_source_dir() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    let entry = "target/wasm32-wasip2/release/maestro_plugin_pi.wasm";
    let (source, manifest) = source_dir("pi2", entry);
    let source_id = manifest.display().to_string();

    service.add_plugin(&store, &source_id).unwrap();

    assert_eq!(snapshot(&store).plugins[0].id, "pi2");
    let dir = maestro_paths.plugin_dir("pi2");
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        fs::read_to_string(&manifest).unwrap(),
        "落位 manifest 为来源原文"
    );
    assert_eq!(
        fs::read(dir.join(PLACED_WASM)).unwrap(),
        builtin::PI_WASM.to_vec()
    );
    assert_eq!(service.list(&store).unwrap()[0].error, None);
    assert!(
        source.path().join(entry).exists(),
        "只删落位副本，不动用户的插件项目目录"
    );
}

#[test]
fn add_plugin_rejects_unrecognized_sources_before_any_io() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    for source in [
        "http://example.com/manifest.json",
        "file:///tmp/manifest.json",
        "git://example.com/x.git",
        "plugins/pi/manifest.json",
    ] {
        let err = service.add_plugin(&store, source).unwrap_err();
        assert!(
            err.contains("无法识别的插件来源"),
            "{source} 应被拒绝：{err}"
        );
        assert!(
            !err.contains("未预置的 URL"),
            "来源形态的判定必须在发起下载之前：{err}"
        );
    }
    assert!(
        snapshot(&store).plugins.is_empty(),
        "被拒绝的来源不得留下条目"
    );
}

#[test]
fn add_plugin_rejects_duplicate_source_before_downloading() {
    let home = temp_home();
    let store = store_at(home.path());
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    // 第二次添加：下载若发生必然失败，据此确认重复检查先于下载。
    fetcher.fail(MANIFEST_URL, "网络不可达");

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("已存在同一来源"), "{err}");
    assert_eq!(snapshot(&store).plugins.len(), 1);
}

#[test]
fn add_plugin_rejects_id_conflict_without_placing() {
    let home = temp_home();
    let maestro_paths = Paths::get();
    fs::create_dir_all(maestro_paths.maestro_dir()).unwrap();
    fs::write(
        maestro_paths.config_path(),
        format!(
            r#"{{"version":1,"providers":{{}},"plugins":[{{"source":"{}","enabled":true,"id":"pi"}}]}}"#,
            builtin::source_of(builtin::BUILTIN_PI_ID)
        ),
    )
    .unwrap();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi"));

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("已被来源 builtin:pi 占用"), "{err}");
    assert_eq!(snapshot(&store).plugins.len(), 1, "冲突不得写条目");
    assert!(!maestro_paths.plugin_dir("pi").exists(), "冲突不得落位");
}

#[test]
fn add_plugin_writes_nothing_when_download_fails() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = StubFetcher::new();
    fetcher.fail(MANIFEST_URL, "网络不可达");
    let service = stub_service(home.path(), fetcher);

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(
        err.contains("下载 manifest 失败") && err.contains("网络不可达"),
        "{err}"
    );
    assert!(snapshot(&store).plugins.is_empty(), "安装失败不得写条目");
    assert!(!maestro_paths.plugins_dir().exists(), "安装失败不得落位");
}

#[test]
fn add_plugin_rejects_wasm_that_is_not_a_component() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = StubFetcher::new();
    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi2", WASM_URL));
    fetcher.serve(WASM_URL, b"not a wasm component".to_vec());
    let service = stub_service(home.path(), fetcher);

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("不是有效的 WASM 组件"), "{err}");
    assert!(snapshot(&store).plugins.is_empty());
    assert!(
        !maestro_paths.plugin_dir("pi2").exists(),
        "校验失败不得落位"
    );
}

/// 安装失败不得在用户主目录下留下配置目录：解析 manifest 不建目录，建目录是
/// 显式的一步且发生在链接期校验之后（ADR 0022）。
#[test]
fn add_plugin_creates_no_config_dir_when_the_wasm_is_invalid() {
    let home = temp_home();
    let store = store_at(home.path());
    let fetcher = StubFetcher::new();
    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi2", WASM_URL));
    fetcher.serve(WASM_URL, b"not a wasm component".to_vec());
    let service = stub_service(home.path(), fetcher);

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("不是有效的 WASM 组件"), "{err}");
    assert!(
        !home.path().join(".pi2").exists(),
        "校验失败不得留下配置目录：{}",
        home.path().join(".pi2").display()
    );
}

/// 同上，但失败发生在 id 冲突预检：冲突在解析配置目录之前就被拒，目录压根没被
/// 建出来（ADR 0022）。
#[test]
fn add_plugin_creates_no_config_dir_when_the_id_conflicts() {
    let home = temp_home();
    let maestro_paths = Paths::get();
    fs::create_dir_all(maestro_paths.maestro_dir()).unwrap();
    fs::write(
        maestro_paths.config_path(),
        format!(
            r#"{{"version":1,"providers":{{}},"plugins":[{{"source":"{}","enabled":true,"id":"pi"}}]}}"#,
            builtin::source_of(builtin::BUILTIN_PI_ID)
        ),
    )
    .unwrap();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi"));

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("已被来源 builtin:pi 占用"), "{err}");
    assert!(
        !home.path().join(".pi").exists(),
        "id 冲突不得留下配置目录：{}",
        home.path().join(".pi").display()
    );
}

/// 一次安装只解析一次 manifest：来源侧解析出的 manifest 直接交给后面的校验
/// 与装配，落位产物不再被重新解析一遍（ADR 0022）。
#[test]
fn add_plugin_parses_the_manifest_only_once() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));

    let before = parse_count();
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    assert_eq!(parse_count() - before, 1, "一次安装只解析一次 manifest");
}

#[test]
fn add_plugin_rejects_config_dir_escaping_its_base() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = StubFetcher::new();
    fetcher.serve(
        MANIFEST_URL,
        // `~` 与 `$HOME` 同义：从基准目录上跳同样被拒。
        manifest_json("pi2", "~/.pi2/../../etc", WASM_URL),
    );
    fetcher.serve(WASM_URL, builtin::PI_WASM.to_vec());
    let service = stub_service(home.path(), fetcher);

    let err = service.add_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("config_dir"), "{err}");
    assert!(snapshot(&store).plugins.is_empty());
    assert!(!maestro_paths.plugin_dir("pi2").exists());
}

/// 下载可能持续数秒：全程不得持有配置存储锁，否则会连锁阻塞所有 Provider / 插件命令。
#[test]
fn add_plugin_does_not_hold_the_store_lock_while_downloading() {
    let home = temp_home();
    let store = Arc::new(store_at(home.path()));
    let service = fetcher_service(
        home.path(),
        Arc::new(LockProbeFetcher::new(Arc::clone(&store), https_stub("pi2"))),
    );

    service.add_plugin(store.as_ref(), MANIFEST_URL).unwrap();

    assert!(service.list(store.as_ref()).unwrap()[0].error.is_none());
}

/// 同 id、不同来源的并发 install：install_lock 串行化整个流程，
/// 恰好一个成功、另一个失败，赢家的落位目录必须保留。
/// 修复前的 race:两个线程都通过预检、各自 save 到同一 plugin_dir(id)、
/// 后写入 store.add_plugin 的线程报错后调用 uninstall 误删赢家的文件。
#[test]
fn concurrent_add_plugin_with_same_id_serializes_and_preserves_winner() {
    use std::thread;

    let home = temp_home();
    let home_path = home.path().to_path_buf();

    let source_a = "https://example.com/a/manifest.json";
    let source_b = "https://example.com/b/manifest.json";
    let wasm_a = "https://example.com/a/plugin.wasm";
    let wasm_b = "https://example.com/b/plugin.wasm";
    let fetcher = StubFetcher::new();
    fetcher.serve(source_a, manifest_json("pi", "$HOME/.pi", wasm_a));
    fetcher.serve(source_b, manifest_json("pi", "$HOME/.pi", wasm_b));
    fetcher.serve(wasm_a, builtin::PI_WASM.to_vec());
    fetcher.serve(wasm_b, builtin::PI_WASM.to_vec());

    let store = Arc::new(store_at(home.path()));
    let service = Arc::new(stub_service(home.path(), fetcher));

    let handles = vec![
        {
            let store = Arc::clone(&store);
            let service = Arc::clone(&service);
            let home = home_path.clone();
            thread::spawn(move || {
                // 子线程 thread_local 为空，需重新设置全局目录。
                crate::testutil::setup_paths(&home);
                service.add_plugin(store.as_ref(), source_a)
            })
        },
        {
            let store = Arc::clone(&store);
            let service = Arc::clone(&service);
            let home = home_path.clone();
            thread::spawn(move || {
                crate::testutil::setup_paths(&home);
                service.add_plugin(store.as_ref(), source_b)
            })
        },
    ];
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

    let successes = results.iter().filter(|r| r.is_ok()).count();
    let failures = results.iter().filter(|r| r.is_err()).count();
    assert_eq!(successes, 1, "恰好一个 install 成功：{results:?}");
    assert_eq!(failures, 1, "另一个 install 失败：{results:?}");

    // 配置文件中恰好一条记录，赢家独享。
    let plugins = snapshot(&store).plugins;
    assert_eq!(plugins.len(), 1, "只有一个 id 落盘");
    assert_eq!(plugins[0].id, "pi", "赢家的 id 落盘");

    // 赢家的落位目录与产物必须保留——这是修复的核心不变量。
    let placed_dir = Paths::get().plugin_dir("pi");
    assert!(
        placed_dir.join(PLACED_MANIFEST).exists(),
        "赢家的 manifest.json 必须保留"
    );
    assert!(
        placed_dir.join(PLACED_WASM).exists(),
        "赢家的 plugin.wasm 必须保留"
    );
}

/// 启停与添加/移除/重载共用 install_lock：安装类操作在途时，启停必须等待。
/// 修复前的 race：移除可插进「写配置条目」与「同步注册表」之间，
/// 留下条目与落位文件都已不在、注册表却仍记着已装载的僵尸项。
#[test]
fn set_enabled_waits_for_the_install_lock() {
    use std::{sync::mpsc, thread, time::Duration};

    let home = temp_home();
    let home_path = home.path().to_path_buf();
    let store = Arc::new(store_at(home.path()));
    let service = Arc::new(stub_service(home.path(), https_stub("pi2")));
    service.add_plugin(store.as_ref(), MANIFEST_URL).unwrap();

    // 主线程占住安装锁：模拟一次进行中的安装类操作。
    let guard = service.install_lock.lock().unwrap();

    let (tx, rx) = mpsc::channel();
    let handle = {
        let store = Arc::clone(&store);
        let service = Arc::clone(&service);
        let home = home_path.clone();
        thread::spawn(move || {
            // 子线程 thread_local 为空，需重新设置全局目录。
            crate::testutil::setup_paths(&home);
            tx.send(service.disable(store.as_ref(), MANIFEST_URL))
                .unwrap();
        })
    };

    // 锁未释放前启停不得完成：抢到锁即说明它没与安装类流程互斥。
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "启停必须在 install_lock 上等待"
    );

    drop(guard);
    handle.join().unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .unwrap()
        .expect("锁释放后启停应当完成");
    assert!(!snapshot(&store).plugins[0].enabled);
}

#[test]
fn set_enabled_disables_and_re_enables_the_plugin() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    service.disable(&store, MANIFEST_URL).unwrap();
    assert!(!snapshot(&store).plugins[0].enabled);
    let view = &service.list(&store).unwrap()[0];
    assert!(!view.enabled);
    assert_eq!(view.error, None);
    assert_eq!(view.id, "pi2");
    assert!(
        view.config_dir.as_ref().unwrap().ends_with(".pi2"),
        "禁用保留 manifest 供展示：{:?}",
        view.config_dir
    );

    service.enable(&store, MANIFEST_URL).unwrap();
    assert!(snapshot(&store).plugins[0].enabled);
    let view = &service.list(&store).unwrap()[0];
    assert!(view.enabled);
    assert_eq!(view.error, None);
    assert_eq!(view.id, "pi2");
}

#[test]
fn set_enabled_enable_fails_without_touching_config_when_placed_files_are_missing() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = stub_service(home.path(), https_stub("pi2"));
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    service.disable(&store, MANIFEST_URL).unwrap();
    fs::remove_dir_all(maestro_paths.plugin_dir("pi2")).unwrap();

    let err = service.enable(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains("读取"), "{err}");
    assert!(
        !snapshot(&store).plugins[0].enabled,
        "装载失败不得改配置条目"
    );
    assert!(!service.list(&store).unwrap()[0].enabled);
}

#[test]
fn set_enabled_unknown_source_is_rejected() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    let err = service.enable(&store, "builtin:ghost").unwrap_err();

    assert!(err.contains("插件条目不存在"), "{err}");
}

#[test]
fn remove_plugin_unloads_memory_deletes_entry_then_dir() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = stub_service(home.path(), https_stub("pi2"));
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    // 插件配置随插件存在（ADR 0018）：移除连落位目录带 config.json 一并删除。
    store
        .with_write(|s| {
            s.set_variables(BTreeMap::from([(
                "HOST".to_owned(),
                "api.example.com".to_owned(),
            )]))
        })
        .unwrap();
    service
        .set_config(
            &store,
            MANIFEST_URL,
            &PluginConfig {
                variables: BTreeMap::from([("HOST".to_owned(), "gateway.local".to_owned())]),
                form: None,
            },
        )
        .unwrap();
    assert!(
        maestro_paths.plugin_dir("pi2").join(PLACED_CONFIG).exists(),
        "前置：插件配置已落盘"
    );

    service.remove_plugin(&store, MANIFEST_URL).unwrap();

    assert!(snapshot(&store).plugins.is_empty(), "配置条目已删除");
    assert!(!maestro_paths.plugin_dir("pi2").exists(), "落位目录已删除");
    assert!(
        !maestro_paths.plugin_dir("pi2").join(PLACED_CONFIG).exists(),
        "插件配置随落位目录一并消失"
    );
    assert!(
        service.entries.read().unwrap().is_empty(),
        "内存注册表已卸载"
    );
    assert!(service.list(&store).unwrap().is_empty());
}

#[test]
fn remove_plugin_is_idempotent_when_the_entry_is_already_gone() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    service
        .remove_plugin(&store, MANIFEST_URL)
        .expect("条目不存在同样成功");
    service
        .remove_plugin(&store, MANIFEST_URL)
        .expect("移除两次同样成功");
}

#[test]
fn remove_plugin_rejects_builtin_source() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    let err = service
        .remove_plugin(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
        .unwrap_err();

    assert!(err.contains("内置插件不可移除"), "{err}");
}

#[test]
fn remove_plugin_keeps_the_user_project_dir_for_file_sources() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    let entry = "target/wasm32-wasip2/release/maestro_plugin_pi.wasm";
    let (source, manifest) = source_dir("pi2", entry);
    let source_id = manifest.display().to_string();
    service.add_plugin(&store, &source_id).unwrap();

    service.remove_plugin(&store, &source_id).unwrap();

    assert!(snapshot(&store).plugins.is_empty());
    assert!(!maestro_paths.plugin_dir("pi2").exists());
    assert!(
        source.path().join(entry).exists(),
        "只删落位副本，不动用户的插件项目目录"
    );
}

#[test]
fn reload_plugin_refetches_and_replaces_the_placed_version() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    // 上游改版：同 id、新的 config_dir。
    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi3", WASM_URL));

    service.reload_plugin(&store, MANIFEST_URL).unwrap();

    let dir = maestro_paths.plugin_dir("pi2");
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi3", WASM_URL),
        "落位目录已替换为新版本"
    );
    let view = &service.list(&store).unwrap()[0];
    assert_eq!(view.error, None);
    assert_eq!(view.id, "pi2");
    assert!(
        view.config_dir.as_ref().unwrap().ends_with(".pi3"),
        "注册表同步新 manifest：{:?}",
        view.config_dir
    );
}

/// 逐文件覆盖（见 ADR 0018）：重新加载只替换 manifest.json 与 plugin.wasm
/// 两个宿主产物，落位目录中的其余文件（如插件配置）保持原样。
#[test]
fn reload_plugin_keeps_unrelated_files_in_the_placed_dir() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    let user_file = maestro_paths.plugin_dir("pi2").join("config.json");
    fs::write(&user_file, r#"{"variables":{}}"#).unwrap();

    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi3", WASM_URL));
    service.reload_plugin(&store, MANIFEST_URL).unwrap();

    assert_eq!(
        fs::read_to_string(&user_file).unwrap(),
        r#"{"variables":{}}"#,
        "落位目录中的非宿主产物文件不被重载冲掉"
    );
    assert_eq!(
        fs::read_to_string(maestro_paths.plugin_dir("pi2").join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi3", WASM_URL),
        "宿主产物照常覆盖为新版本"
    );
}

/// 「重载失败旧版本保持可用」的保证已取消（见 ADR 0018）：先 manifest、后 wasm
/// 的逐文件覆盖在写 wasm 失败时停在「新 manifest + 旧 wasm」的混合态，
/// 错误直接返回、注册表保持旧状态，恢复手段是从来源重新加载。
#[test]
fn reload_plugin_write_failure_leaves_a_mixed_placed_state() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    // 上游改版后，把落位的 plugin.wasm 换成同名目录：覆盖 wasm 必然失败。
    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi3", WASM_URL));
    let placed_wasm = maestro_paths.plugin_dir("pi2").join(PLACED_WASM);
    fs::remove_file(&placed_wasm).unwrap();
    fs::create_dir(&placed_wasm).unwrap();

    let err = service.reload_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(err.contains(PLACED_WASM), "{err}");
    assert_eq!(
        fs::read_to_string(maestro_paths.plugin_dir("pi2").join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi3", WASM_URL),
        "manifest 已覆盖为新版本，落位处于混合态"
    );
    assert!(placed_wasm.is_dir(), "覆盖失败的 wasm 保持原样");
    let view = &service.list(&store).unwrap()[0];
    assert_eq!(view.error, None);
    assert_eq!(view.id, "pi2");
    assert!(
        view.config_dir.as_ref().unwrap().ends_with(".pi2"),
        "注册表保持旧状态：{:?}",
        view.config_dir
    );
}

#[test]
fn reload_plugin_rejects_upstream_id_change_and_keeps_old_state() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    // 上游把 id 改成了 pi3：落位目录由条目 id 定位，id 漂移会架空映射（见 ADR 0006）。
    fetcher.serve(MANIFEST_URL, manifest_json("pi3", "$HOME/.pi2", WASM_URL));

    let err = service.reload_plugin(&store, MANIFEST_URL).unwrap_err();

    assert!(
        err.contains("pi2") && err.contains("pi3") && err.contains("拒绝重新加载"),
        "{err}"
    );
    assert_eq!(
        snapshot(&store).plugins[0].id,
        "pi2",
        "拒绝时不得改配置条目"
    );
    let dir = maestro_paths.plugin_dir("pi2");
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi2", WASM_URL),
        "拒绝时旧版本保持可用"
    );
    assert_eq!(service.list(&store).unwrap()[0].id, "pi2");
    assert!(
        !maestro_paths.plugin_dir("pi3").exists(),
        "拒绝时不得落位新目录"
    );
}

#[test]
fn reload_plugin_keeps_the_disabled_state_with_a_fresh_manifest() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let fetcher = Arc::new(https_stub("pi2"));
    let service = fetcher_service(home.path(), fetcher.clone());
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    service.disable(&store, MANIFEST_URL).unwrap();

    fetcher.serve(MANIFEST_URL, manifest_json("pi2", "$HOME/.pi3", WASM_URL));
    service.reload_plugin(&store, MANIFEST_URL).unwrap();

    assert!(
        !snapshot(&store).plugins[0].enabled,
        "重新加载不改条目的 enabled"
    );
    let dir = maestro_paths.plugin_dir("pi2");
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        manifest_json("pi2", "$HOME/.pi3", WASM_URL)
    );
    let view = &service.list(&store).unwrap()[0];
    assert!(!view.enabled);
    assert_eq!(view.error, None);
    assert_eq!(view.id, "pi2");
    assert!(
        view.config_dir.as_ref().unwrap().ends_with(".pi3"),
        "禁用态仍以新 manifest 供展示：{:?}",
        view.config_dir
    );
}

#[test]
fn reload_plugin_rejects_unknown_sources() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    let err = service.reload_plugin(&store, MANIFEST_URL).unwrap_err();
    assert!(err.contains("插件条目不存在"), "{err}");
}

/// 内置插件的「重新加载」按内嵌字节重建落位副本：损坏的宿主副本可被恢复，
/// 配置条目（`enabled` 等）保持不变。
#[test]
fn reload_builtin_plugin_restores_a_corrupted_placed_copy() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    assert_eq!(
        snapshot(&store).plugins.len(),
        builtin::BUILTINS.len(),
        "启动补装全部内置插件"
    );

    // 故意损坏宿主落位的 wasm：重新加载必须按内嵌字节还原。
    let placed_wasm = maestro_paths.plugin_dir("pi").join(PLACED_WASM);
    fs::write(&placed_wasm, b"corrupted").unwrap();

    service
        .reload_plugin(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
        .unwrap();

    assert_eq!(
        fs::read(&placed_wasm).unwrap(),
        builtin::PI_WASM.to_vec(),
        "宿主副本已按内嵌字节恢复"
    );
    let views = service.list(&store).unwrap();
    let view = plugin_record(&views, builtin::BUILTIN_PI_ID);
    assert_eq!(view.error, None);
    assert!(
        plugin_entry(&snapshot(&store).plugins, builtin::BUILTIN_PI_ID).enabled,
        "配置条目未被改动"
    );
}

/// 全新主目录：内置插件与其余来源同一安装管线（落位 + 写条目），且可重复启动。
#[test]
fn startup_installs_missing_builtin_plugin_like_any_other_source() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();

    let plugins = snapshot(&store).plugins;
    assert_eq!(
        plugins.len(),
        builtin::BUILTINS.len(),
        "启动时补装缺失的内置插件"
    );
    let pi = plugin_entry(&plugins, builtin::BUILTIN_PI_ID);
    assert_eq!(pi.source, builtin::source_of(builtin::BUILTIN_PI_ID));
    assert!(pi.enabled);
    assert!(
        maestro_paths
            .plugin_dir("pi")
            .join(PLACED_MANIFEST)
            .exists()
            && maestro_paths.plugin_dir("pi").join(PLACED_WASM).exists(),
        "内置插件与其余来源一样落位到磁盘"
    );

    let views = service.list(&store).unwrap();
    assert_eq!(views.len(), builtin::BUILTINS.len());
    let view = plugin_record(&views, builtin::BUILTIN_PI_ID);
    assert!(view.builtin);
    assert_eq!(view.error, None, "{:?}", view.error);

    // 再次启动：条目已存在，不重复安装，注册表照常重建。
    service.startup(&store).unwrap();
    assert_eq!(
        snapshot(&store).plugins.len(),
        builtin::BUILTINS.len(),
        "重复启动不产生重复条目"
    );
    let views = service.list(&store).unwrap();
    assert_eq!(plugin_record(&views, builtin::BUILTIN_PI_ID).error, None);
}

/// 升级后首次启动即生效（ADR 0024）：落位 wasm 与内嵌字节不同即视为过期，
/// 启动时按内嵌字节重建——用户不必手动「重新加载」。
#[test]
fn startup_rebuilds_a_builtin_plugin_whose_placed_wasm_differs_from_the_embedded_bytes() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    let placed_wasm = maestro_paths.plugin_dir("pi").join(PLACED_WASM);
    let source = builtin::source_of(builtin::BUILTIN_PI_ID);

    // 插件配置先落好：重建逐文件覆盖宿主产物，不碰它（ADR 0018）。
    store
        .with_write(|s| {
            s.set_variables(BTreeMap::from([(
                "HOST".to_owned(),
                "api.example.com".to_owned(),
            )]))
        })
        .unwrap();
    let config = PluginConfig {
        variables: BTreeMap::from([("HOST".to_owned(), "gateway.local".to_owned())]),
        form: Some(serde_json::json!({"model": "kimi"})),
    };
    service.set_config(&store, &source, &config).unwrap();

    // 模拟旧版本：落位的 wasm 换成了别的字节（判定只看字节，不看它是否合法）。
    fs::write(&placed_wasm, b"older wasm bytes").unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read(&placed_wasm).unwrap(),
        builtin::PI_WASM.to_vec(),
        "落位 wasm 已按内嵌字节重建"
    );
    let views = service.list(&store).unwrap();
    assert_eq!(
        plugin_record(&views, builtin::BUILTIN_PI_ID).error,
        None,
        "重建后条目不再有错误"
    );
    assert_eq!(
        snapshot(&store).plugins.len(),
        builtin::BUILTINS.len(),
        "重建不改配置条目"
    );
    assert_eq!(
        service.get_config(&store, &source).unwrap(),
        config,
        "重建不冲掉插件配置"
    );
}

/// 落位 manifest 与内嵌原文不同时同样重建（ADR 0024）：重建后配置目录与表单
/// 声明回到内嵌 manifest 的样子。
#[test]
fn startup_rebuilds_a_builtin_plugin_whose_placed_manifest_differs_from_the_embedded_bytes() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    let id = builtin::BUILTIN_CLAUDE_CODE_ID;
    let placed_manifest = maestro_paths.plugin_dir(id).join(PLACED_MANIFEST);

    // 篡改落位 manifest 的表单声明：模拟旧版本随包分发的那一份。
    let mut tampered: serde_json::Value =
        serde_json::from_str(builtin::CLAUDE_CODE_MANIFEST_JSON).unwrap();
    tampered["settings_schema"]["required"] = serde_json::json!([]);
    fs::write(&placed_manifest, serde_json::to_string(&tampered).unwrap()).unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read_to_string(&placed_manifest).unwrap(),
        builtin::CLAUDE_CODE_MANIFEST_JSON,
        "落位 manifest 已按内嵌原文重建"
    );
    let views = service.list(&store).unwrap();
    let view = plugin_record(&views, id);
    assert_eq!(view.error, None);
    let schema = view
        .settings_schema
        .as_ref()
        .expect("重建后表单声明来自新的 manifest");
    assert_eq!(
        schema["required"],
        serde_json::json!(["provider_slug"]),
        "列表暴露的表单声明来自新 manifest"
    );
}

/// 落位副本损坏到装载失败（条目进错误态）时，启动把它重建回来：错误态自愈。
#[test]
fn startup_recovers_a_builtin_plugin_whose_placed_copy_failed_to_load() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    let placed_manifest = maestro_paths.plugin_dir("pi").join(PLACED_MANIFEST);

    // 破坏到装载失败：manifest 不是合法 JSON，解析必然失败。
    fs::write(&placed_manifest, "{ not json").unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read_to_string(&placed_manifest).unwrap(),
        builtin::PI_MANIFEST_JSON,
        "损坏的落位副本已按内嵌原文重建"
    );
    let views = service.list(&store).unwrap();
    let view = plugin_record(&views, builtin::BUILTIN_PI_ID);
    assert_eq!(view.error, None, "错误态自愈：{:?}", view.error);
    assert!(
        view.config_dir.is_some(),
        "重建后条目回到已装载态，而不是错误态"
    );
}

/// 落位目录被误删、配置条目还在时自动重建（ADR 0024）：读不出来即视为过期。
#[test]
fn startup_rebuilds_a_builtin_plugin_whose_placed_dir_is_gone() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    let dir = maestro_paths.plugin_dir("pi");
    fs::remove_dir_all(&dir).unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        builtin::PI_MANIFEST_JSON,
        "落位目录已重建"
    );
    assert_eq!(
        fs::read(dir.join(PLACED_WASM)).unwrap(),
        builtin::PI_WASM.to_vec()
    );
    let views = service.list(&store).unwrap();
    assert_eq!(plugin_record(&views, builtin::BUILTIN_PI_ID).error, None);
}

/// 禁用中的内置插件同样重建（ADR 0024），且禁用状态保持不变——重建不替用户
/// 启用插件，也不装载它。
#[test]
fn startup_rebuilds_a_disabled_builtin_plugin_without_enabling_it() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    let source = builtin::source_of(builtin::BUILTIN_PI_ID);

    service.startup(&store).unwrap();
    service.disable(&store, &source).unwrap();

    let placed_wasm = maestro_paths.plugin_dir("pi").join(PLACED_WASM);
    fs::write(&placed_wasm, b"older wasm bytes").unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read(&placed_wasm).unwrap(),
        builtin::PI_WASM.to_vec(),
        "禁用中的内置插件同样重建"
    );
    assert!(
        !plugin_entry(&snapshot(&store).plugins, builtin::BUILTIN_PI_ID).enabled,
        "禁用状态保持不变"
    );
    let views = service.list(&store).unwrap();
    let view = plugin_record(&views, builtin::BUILTIN_PI_ID);
    assert!(!view.enabled);
    assert_eq!(view.error, None);

    // 重建不装载：禁用中的插件仍不参与投影。
    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);
    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &ResolvedSecrets::new())
        .unwrap();
    let pi = plugin_outcome(&reports, builtin::BUILTIN_PI_ID);
    assert_eq!(
        pi.status,
        ProjectionStatus::Skipped,
        "重建后仍不装载：{:?}",
        pi.reason
    );
    assert_eq!(pi.reason.as_deref(), Some("插件已禁用"));
}

/// 重建失败不阻塞启动（ADR 0024）：条目停在错误态，下次启动自动重试并恢复。
#[test]
fn startup_keeps_going_when_rebuilding_a_builtin_copy_fails() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    let dir = maestro_paths.plugin_dir("pi");
    // 落位 wasm 换成同名目录：重建写不进去（逐文件覆盖，见 ADR 0018）。
    fs::remove_file(dir.join(PLACED_WASM)).unwrap();
    fs::create_dir(dir.join(PLACED_WASM)).unwrap();

    service.startup(&store).unwrap();

    let views = service.list(&store).unwrap();
    assert!(
        plugin_record(&views, builtin::BUILTIN_PI_ID)
            .error
            .is_some(),
        "重建失败时条目停在错误态"
    );

    // 修好落位目录：下次启动自动重试并恢复。
    fs::remove_dir(dir.join(PLACED_WASM)).unwrap();
    service.startup(&store).unwrap();

    let views = service.list(&store).unwrap();
    assert_eq!(
        plugin_record(&views, builtin::BUILTIN_PI_ID).error,
        None,
        "下次启动重试并恢复"
    );
    assert_eq!(
        fs::read(dir.join(PLACED_WASM)).unwrap(),
        builtin::PI_WASM.to_vec(),
        "落位副本已按内嵌字节重建"
    );
}

/// 内嵌字节未变时不重写落位目录（ADR 0024）：没有无谓的磁盘写入。
///
/// 用日志窗口而不是 mtime 断言：落位走临时文件 + rename，mtime 断言有时间精度
/// 导致的假通过风险。
#[test]
fn startup_does_not_rewrite_an_unchanged_builtin_placed_copy() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());

    let first = crate::logging::capture::capture_window();
    service.startup(&store).unwrap();
    assert!(
        first
            .lines()
            .iter()
            .any(|line| line.contains("placed plugin:")),
        "首次启动补装内置插件，确实写了落位目录"
    );
    drop(first);

    let second = crate::logging::capture::capture_window();
    service.startup(&store).unwrap();
    assert!(
        !second
            .lines()
            .iter()
            .any(|line| line.contains("placed plugin:")),
        "与内嵌字节一致时不重写落位目录：{:?}",
        second.lines()
    );
}

/// 一个内置插件重建失败不影响另一个（ADR 0024）：两者各自独立判定与重建。
#[test]
fn startup_rebuilds_each_builtin_plugin_independently() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();
    // pi 的落位 wasm 换成同名目录：重建必然写不进去。
    let pi_wasm = maestro_paths.plugin_dir("pi").join(PLACED_WASM);
    fs::remove_file(&pi_wasm).unwrap();
    fs::create_dir(&pi_wasm).unwrap();
    // claude-code 的落位 wasm 换成别的字节：重建必然发生。
    let claude_wasm = maestro_paths
        .plugin_dir(builtin::BUILTIN_CLAUDE_CODE_ID)
        .join(PLACED_WASM);
    fs::write(&claude_wasm, b"older wasm bytes").unwrap();

    service.startup(&store).unwrap();

    let views = service.list(&store).unwrap();
    assert!(
        plugin_record(&views, builtin::BUILTIN_PI_ID)
            .error
            .is_some(),
        "重建失败的那个仍停在错误态"
    );
    assert_eq!(
        plugin_record(&views, builtin::BUILTIN_CLAUDE_CODE_ID).error,
        None,
        "另一个照常重建，不受牵连"
    );
    assert_eq!(
        fs::read(&claude_wasm).unwrap(),
        builtin::CLAUDE_CODE_WASM.to_vec(),
        "另一个的落位副本已重建"
    );
}

/// 条目引用了已从内置清单移除的 id 时维持原状（ADR 0024）：不判定、不重建、
/// 不改动——无从查表就不动。
#[test]
fn startup_leaves_an_entry_of_an_removed_builtin_id_untouched() {
    let home = temp_home();
    let maestro_paths = Paths::get();
    fs::create_dir_all(maestro_paths.maestro_dir()).unwrap();
    fs::write(
        maestro_paths.config_path(),
        r#"{"version":1,"providers":{},"plugins":[{"source":"builtin:ghost","enabled":true,"id":"ghost"}]}"#,
    )
    .unwrap();
    let store = store_at(home.path());
    let service = test_service(home.path());

    service.startup(&store).unwrap();

    let plugins = snapshot(&store).plugins;
    assert_eq!(
        plugins.len(),
        builtin::BUILTINS.len() + 1,
        "未知内置 id 的条目原样保留"
    );
    let ghost = plugin_entry(&plugins, "ghost");
    assert_eq!(ghost.source, "builtin:ghost");
    assert!(
        !maestro_paths.plugin_dir("ghost").exists(),
        "未知内置 id 不落位、不重建"
    );
}

/// 范围只到内置来源（ADR 0024）：https 来源的落位副本在启动时不被改写——
/// 它们没有权威基准，改不改由用户自己决定。
#[test]
fn startup_leaves_the_placed_copy_of_a_non_builtin_source_untouched() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = stub_service(home.path(), https_stub("pi2"));
    service.add_plugin(&store, MANIFEST_URL).unwrap();

    let placed_wasm = maestro_paths.plugin_dir("pi2").join(PLACED_WASM);
    fs::write(&placed_wasm, b"third-party bytes").unwrap();

    service.startup(&store).unwrap();

    assert_eq!(
        fs::read(&placed_wasm).unwrap(),
        b"third-party bytes".to_vec(),
        "第三方来源的落位副本不被启动时悄悄改写"
    );
}

/// 内置来源按 source 精确分派（issue #56）：此前任何 `builtin:` 来源都返回 pi 的
/// manifest 与 wasm，`builtin:claude-code` 会静默落位成 pi。这条回归钉住分派行为。
#[test]
fn builtin_source_dispatches_to_its_own_manifest_and_wasm() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());

    service.startup(&store).unwrap();

    let plugins = snapshot(&store).plugins;
    let ids: BTreeSet<&str> = plugins.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(
        ids,
        BTreeSet::from(["pi", "claude-code", "deepseek-harness"]),
        "内置插件 id 集合"
    );
    for (index, plugin) in builtin::BUILTINS.iter().enumerate() {
        for other in &builtin::BUILTINS[index + 1..] {
            assert_ne!(
                plugin.wasm, other.wasm,
                "内置产物 {} 与 {} 必须是各自编译的 wasm",
                plugin.id, other.id
            );
        }
    }

    // builtin:claude-code 落位的是 Claude Code 自己的 manifest 与 wasm。
    let dir = maestro_paths.plugin_dir(builtin::BUILTIN_CLAUDE_CODE_ID);
    assert_eq!(
        fs::read_to_string(dir.join(PLACED_MANIFEST)).unwrap(),
        builtin::CLAUDE_CODE_MANIFEST_JSON,
        "落位 manifest 为 Claude Code 自己的 manifest"
    );
    assert_eq!(
        fs::read(dir.join(PLACED_WASM)).unwrap(),
        builtin::CLAUDE_CODE_WASM.to_vec(),
        "落位 wasm 为 Claude Code 自己的产物"
    );

    // 未知的 builtin: 来源报错，不回落（回落会把别人的产物落位到该来源名下）。
    let err = service.add_plugin(&store, "builtin:ghost").unwrap_err();
    assert!(err.contains("未知的内置插件来源"), "{err}");
    assert!(
        !maestro_paths.plugin_dir("ghost").exists(),
        "未知来源不得落位"
    );
}

/// 逐插件报告：applied / failed / skipped 分类，单插件失败不影响其它插件。
#[test]
fn write_providers_reports_per_plugin_and_isolates_failures() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let fetcher = https_stub("pi2");
    fetcher.serve(
        "https://example.com/pi3/manifest.json",
        manifest_json("pi3", "$HOME/.pi3", WASM_URL),
    );
    let service = stub_service(home.path(), fetcher);

    service.add_plugin(&store, MANIFEST_URL).unwrap();
    service
        .add_plugin(&store, "https://example.com/pi3/manifest.json")
        .unwrap();
    service
        .disable(&store, "https://example.com/pi3/manifest.json")
        .unwrap();

    // 直接注入注册表的两种异常态：坏 wasm 的 Loaded 与显式 Error。
    // 装载走服务同一套平台目录（基准落在临时主目录，不读真实环境）。
    let bad = PlacedPlugin::new(
        &home.path().join("pibad"),
        manifest_json("pibad", "$HOME/.pibad", "plugin.wasm"),
        b"not a wasm component",
    )
    .load(&Paths::get())
    .unwrap();
    let mut entries = service.entries.write().unwrap();
    entries.insert("pibad".to_owned(), PluginState::Loaded(Arc::new(bad)));
    entries.insert(
        "pierr".to_owned(),
        PluginState::Error("配置已损坏".to_owned()),
    );
    drop(entries);

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);

    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &ResolvedSecrets::new())
        .unwrap();

    let by_id: HashMap<&str, &PluginOutcome> = reports
        .iter()
        .map(|report| (report.id.as_str(), report))
        .collect();
    assert_eq!(reports.len(), 4, "每个注册表条目一份报告");
    let applied = by_id.get("pi2").unwrap();
    assert_eq!(applied.status, ProjectionStatus::Applied);
    assert_eq!(applied.files.len(), 1);
    let reported = Path::new(&applied.files[0]);
    assert!(
        reported.is_absolute() && reported.ends_with("agent/models.json"),
        "files 是宿主绝对路径：{:?}",
        applied.files
    );
    let failed = by_id.get("pibad").unwrap();
    assert_eq!(failed.status, ProjectionStatus::Failed);
    assert!(
        failed
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("不是有效的 WASM 组件"),
        "{:?}",
        failed.reason
    );
    assert_eq!(
        by_id.get("pi3").unwrap().status,
        ProjectionStatus::Skipped,
        "禁用态跳过"
    );
    assert_eq!(
        by_id.get("pi3").unwrap().reason.as_deref(),
        Some("插件已禁用")
    );
    assert_eq!(
        by_id.get("pierr").unwrap().status,
        ProjectionStatus::Skipped,
        "错误态跳过"
    );
    assert_eq!(
        by_id.get("pierr").unwrap().reason.as_deref(),
        Some("配置已损坏")
    );
}

/// L2 金丝雀（ADR 0008）：以带唯一 canary key 的 provider 跑真实投影路径
/// （内置 pi 组件实例化 + 写投影），在捕获窗口内断言全部输出不含该值——
/// 把「api_key 绝不进日志」变成可执行断言。
#[test]
fn projection_path_never_logs_the_api_key() {
    use crate::provider::Protocol;

    let window = crate::logging::capture::capture_window();
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let canary = "sk-canary-1eaf9c0b";
    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            api_key: SecretText::Plaintext(canary.to_owned()),
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);

    // 凭证确实进了插件（解析结果），canary 的日志断言才有意义。
    let mut secrets = ResolvedSecrets::new();
    secrets.insert("gateway".to_owned(), Some(canary.to_owned()));

    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &secrets)
        .unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let logs = window.lines();
    // 先证捕获窗口确实覆盖了这条真实投影路径，canary 断言才有意义。
    assert!(
        logs.iter()
            .any(|line| line.ends_with("projecting providers: id=pi")),
        "捕获输出应包含投影步骤的 DEBUG 行：{logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains(canary)),
        "api_key 绝不进入日志输出：{logs:?}"
    );
}

/// L2 金丝雀（ADR 0008）：凭证不止 api_key——自定义 header 的**值**合同上也可含
/// 凭证（WIT 合同与 `crates/maestro-plugin-sdk/README.md` 同此声明）。同一条真实
/// 投影路径上换用唯一 canary header 值再跑一遍，窗口内断言输出不含该值。
#[test]
fn projection_path_never_logs_custom_header_values() {
    use crate::provider::Protocol;

    let window = crate::logging::capture::capture_window();
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let canary = "gw-canary-7c41d8e2";
    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            custom_header: BTreeMap::from([("X-Gateway-Key".to_owned(), canary.to_owned())]),
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);

    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &ResolvedSecrets::new())
        .unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let logs = window.lines();
    // 先证捕获窗口确实覆盖了这条真实投影路径，canary 断言才有意义。
    assert!(
        logs.iter()
            .any(|line| line.ends_with("projecting providers: id=pi")),
        "捕获输出应包含投影步骤的 DEBUG 行：{logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains(canary)),
        "自定义 header 值绝不进入日志输出：{logs:?}"
    );
}

/// 投影前宿主先插值（ADR 0015）：占位符在调用插件前替换为变量值，
/// 插件只收到替换后的字面值。
#[test]
fn write_providers_interpolates_placeholders_before_projection() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://${HOST}/v1".to_owned(),
            )]),
            api_key: SecretText::Plaintext("sk-literal".to_owned()),
            ..Provider::default()
        },
    )]);
    let variables = BTreeMap::from([("HOST".to_owned(), "api.example.com".to_owned())]);
    // 解析出的凭证（投影前从密钥链取回的那一份）：原样进插件，不参与插值。
    let mut secrets = ResolvedSecrets::new();
    secrets.insert("gateway".to_owned(), Some("sk-literal".to_owned()));

    let reports = service
        .write_providers(&providers, &variables, &secrets)
        .unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let written: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".pi").join("agent").join("models.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        written["providers"]["gateway"]["baseUrl"],
        "https://api.example.com/v1"
    );
    assert_eq!(
        written["providers"]["gateway"]["apiKey"], "sk-literal",
        "api_key 原样投影、不参与插值"
    );
}

/// 投影按插件读取插件配置（ADR 0018）：全局变量表 ⊕ 该插件的 `variables` 覆盖
/// 后再插值——同一占位符在不同插件下解析出不同值，未覆盖的沿用全局默认；
/// `form` 段的存在不影响投影（宿主只把它递送给组件，不参与插值）。
#[test]
fn write_providers_merges_plugin_variable_overrides_per_plugin() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));
    service.startup(&store).unwrap();
    // https 来源由替身 fetcher 显式安装；startup 只补装缺失的内置插件。
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    let variables = BTreeMap::from([("HOST".to_owned(), "api.example.com".to_owned())]);
    store
        .with_write(|s| s.set_variables(variables.clone()))
        .unwrap();

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://${HOST}/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);

    // 未覆盖的内置 pi 沿用全局默认；pi2 覆盖同一变量解析出不同值。
    service
        .set_config(
            &store,
            MANIFEST_URL,
            &PluginConfig {
                variables: BTreeMap::from([("HOST".to_owned(), "gateway.local".to_owned())]),
                form: Some(serde_json::json!({"model": "kimi"})),
            },
        )
        .unwrap();

    let reports = service
        .write_providers(&providers, &variables, &ResolvedSecrets::new())
        .unwrap();

    let by_id: HashMap<&str, &PluginOutcome> = reports
        .iter()
        .map(|report| (report.id.as_str(), report))
        .collect();
    assert_eq!(
        by_id.get("pi").unwrap().status,
        ProjectionStatus::Applied,
        "{:?}",
        reports
    );
    assert_eq!(
        by_id.get("pi2").unwrap().status,
        ProjectionStatus::Applied,
        "{:?}",
        reports
    );
    let written: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".pi").join("agent").join("models.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        written["providers"]["gateway"]["baseUrl"], "https://api.example.com/v1",
        "未覆盖的插件沿用全局变量表"
    );
    let overridden: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".pi2").join("agent").join("models.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        overridden["providers"]["gateway"]["baseUrl"], "https://gateway.local/v1",
        "同一占位符在覆盖插件下解析出不同值"
    );
}

/// 任一字段解析失败即整插件 failed：不调用插件、不写任何文件，
/// 原因含 slug + 字段名 + 变量名，不含值与密钥（ADR 0015）。
#[test]
fn write_providers_fails_the_whole_plugin_and_writes_nothing_on_interpolation_error() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://${UNDEFINED_VAR}/v1".to_owned(),
            )]),
            api_key: SecretText::Plaintext("sk-canary-must-not-leak".to_owned()),
            ..Provider::default()
        },
    )]);

    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &ResolvedSecrets::new())
        .unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Failed);
    let reason = pi.reason.as_deref().unwrap();
    assert!(reason.contains("gateway"), "{reason}");
    assert!(reason.contains("base_url.openai-completions"), "{reason}");
    assert!(reason.contains("UNDEFINED_VAR"), "{reason}");
    assert!(
        !reason.contains("sk-canary-must-not-leak"),
        "失败原因不得携带值与密钥：{reason}"
    );
    assert!(
        !home.path().join(".pi").join("agent").exists(),
        "插值失败不得实例化插件、不得写任何文件"
    );
}

/// 插件配置读取/解析失败即整插件 failed（ADR 0018，不静默降级为空配置）：
/// 不实例化、不调用插件、不写任何文件，原因含损坏文件的路径。
#[test]
fn write_providers_fails_the_whole_plugin_when_its_plugin_config_is_corrupt() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();
    let maestro_paths = Paths::get();
    fs::write(
        maestro_paths.plugin_dir("pi").join(PLACED_CONFIG),
        "{ not json",
    )
    .unwrap();

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            ..Provider::default()
        },
    )]);

    let reports = service
        .write_providers(&providers, &BTreeMap::new(), &ResolvedSecrets::new())
        .unwrap();

    let report = plugin_outcome(&reports, "pi");
    assert_eq!(report.status, ProjectionStatus::Failed);
    let reason = report.reason.as_deref().unwrap();
    assert!(reason.contains("插件配置已损坏"), "{reason}");
    assert!(
        reason.contains(
            &maestro_paths
                .plugin_dir("pi")
                .join(PLACED_CONFIG)
                .display()
                .to_string()
        ),
        "失败原因应含损坏文件的路径：{reason}"
    );
    assert!(
        !home.path().join(".pi").join("agent").exists(),
        "插件配置损坏不得实例化插件、不得写任何文件"
    );
}

/// 先插值、后映射端点：解析为空串的端点按未配置处理（ADR 0015），
/// 走既有的合法跳过路径而非失败。
#[test]
fn endpoint_that_interpolates_to_empty_counts_as_unconfigured() {
    use crate::provider::Protocol;

    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let providers = BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            base_url: BTreeMap::from([(Protocol::OpenaiCompletions, "${EMPTY}".to_owned())]),
            ..Provider::default()
        },
    )]);
    let variables = BTreeMap::from([("EMPTY".to_owned(), String::new())]);

    let reports = service
        .write_providers(&providers, &variables, &ResolvedSecrets::new())
        .unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    assert_eq!(pi.skipped.len(), 1);
    assert_eq!(pi.skipped[0].slug, "gateway");
    assert_eq!(pi.skipped[0].reason, "未配置任何协议端点");
}

/// 新装插件开箱即用（ADR 0018）：config.json 不存在视为「无覆盖、无表单」，
/// 而非报错。
#[test]
fn get_plugin_config_returns_no_overrides_and_no_form_for_a_freshly_installed_plugin() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let config = service
        .get_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
        .unwrap();

    assert!(config.variables.is_empty(), "{:?}", config.variables);
    assert_eq!(config.form, None);
}

/// 写入即整包替换（ADR 0018）：variables 覆盖与 form 落到 `<id>/config.json`，
/// 结构为 `{ "variables": {…}, "form": {…} }`，经读命令原样回读。
#[test]
fn set_plugin_config_persists_variables_and_form_and_reads_back() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    service.startup(&store).unwrap();
    store
        .with_write(|s| {
            s.set_variables(BTreeMap::from([(
                "HOST".to_owned(),
                "api.example.com".to_owned(),
            )]))
        })
        .unwrap();

    let config = PluginConfig {
        variables: BTreeMap::from([("HOST".to_owned(), "gateway.local".to_owned())]),
        form: Some(serde_json::json!({"model": "kimi"})),
    };
    service
        .set_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID), &config)
        .unwrap();

    let config_path = maestro_paths.plugin_dir("pi").join(PLACED_CONFIG);
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(raw["variables"]["HOST"], "gateway.local");
    assert_eq!(raw["form"]["model"], "kimi");
    assert_eq!(
        service
            .get_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
            .unwrap(),
        config
    );
}

/// 覆盖的变量名必须已在全局变量表中声明：未声明即报错，且不落盘；
/// 报错含变量名（标识符），不含变量值。
#[test]
fn set_plugin_config_rejects_variables_not_declared_in_the_global_table() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let config = PluginConfig {
        variables: BTreeMap::from([("UNDECLARED".to_owned(), "sk-canary".to_owned())]),
        form: None,
    };
    let err = service
        .set_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID), &config)
        .unwrap_err();

    assert!(err.contains("未在全局变量表中声明"), "{err}");
    assert!(err.contains("UNDECLARED"), "{err}");
    assert!(!err.contains("sk-canary"), "报错不得携带变量值：{err}");
    assert!(
        !maestro_paths.plugin_dir("pi").join(PLACED_CONFIG).exists(),
        "被拒绝的写入不得落盘"
    );
}

/// 插件条目不存在时，先报「条目不存在」而不是「变量未声明」。
///
/// 条目与变量表同取一次读锁（见 `PluginStore::plugin_entry_with_variables`），
/// 读条目在前，故条目缺失先于变量校验暴露。两条消息各自都成立，但根因是
/// 插件根本不存在——先报它，用户才不会去查一个根本没被写入的变量。
/// 该顺序由此用例钉住：把端口拆回「先校验变量、再查条目」时它会变红。
/// （拆成两次读锁不影响本用例——先查条目这个次序由快照方法本身决定。）
#[test]
fn set_plugin_config_reports_the_missing_plugin_before_the_undeclared_variable() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let config = PluginConfig {
        variables: BTreeMap::from([("UNDECLARED".to_owned(), "sk-canary".to_owned())]),
        form: None,
    };
    let err = service
        .set_config(&store, "https://example.com/nope/manifest.json", &config)
        .unwrap_err();

    assert!(err.contains("插件条目不存在"), "{err}");
    assert!(
        !err.contains("未在全局变量表中声明"),
        "条目缺失应先于变量校验暴露：{err}"
    );
    assert!(!err.contains("sk-canary"), "报错不得携带变量值：{err}");
}

/// 插件配置损坏时报错并给出可读原因（含文件路径），不静默降级为「无覆盖」。
#[test]
fn get_plugin_config_reports_corruption_instead_of_degrading() {
    let home = temp_home();
    let store = store_at(home.path());
    let maestro_paths = Paths::get();
    let service = test_service(home.path());
    service.startup(&store).unwrap();
    fs::write(
        maestro_paths.plugin_dir("pi").join(PLACED_CONFIG),
        "{ not json",
    )
    .unwrap();

    let err = service
        .get_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
        .unwrap_err();

    assert!(err.contains("插件配置已损坏"), "{err}");
    assert!(
        err.contains(
            &maestro_paths
                .plugin_dir("pi")
                .join(PLACED_CONFIG)
                .display()
                .to_string()
        ),
        "报错应含文件路径：{err}"
    );
}

/// 端到端（真实内置 pi 产物）：经写命令落盘的插件配置在重载后仍在——
/// 逐文件覆盖只替换 manifest.json 与 plugin.wasm 两个宿主产物（ADR 0018），
/// 本测试覆盖「经服务层写入」的完整路径。
#[test]
fn set_plugin_config_survives_a_plugin_reload() {
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();
    store
        .with_write(|s| {
            s.set_variables(BTreeMap::from([(
                "HOST".to_owned(),
                "api.example.com".to_owned(),
            )]))
        })
        .unwrap();

    let config = PluginConfig {
        variables: BTreeMap::from([("HOST".to_owned(), "gateway.local".to_owned())]),
        form: Some(serde_json::json!({"model": "kimi"})),
    };
    service
        .set_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID), &config)
        .unwrap();
    service
        .reload_plugin(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
        .unwrap();

    assert_eq!(
        service
            .get_config(&store, &builtin::source_of(builtin::BUILTIN_PI_ID))
            .unwrap(),
        config,
        "重载不冲掉经命令写入的插件配置"
    );
}

/// `apply_providers`（服务层入口）：逐插件的失败不是命令的失败——命令整体成功，
/// 但失败的那个插件要留下 id 与原因。服务层按插件各记一条，命令层只报整体成败。
#[test]
fn apply_providers_logs_each_failed_plugin_with_its_reason() {
    let window = crate::logging::capture::capture_window();
    let home = temp_home();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();
    let maestro_paths = Paths::get();
    fs::write(
        maestro_paths.plugin_dir("pi").join(PLACED_CONFIG),
        "{ not json",
    )
    .unwrap();

    let reports = service.apply_providers(&store, &store).unwrap();

    let pi = reports
        .iter()
        .find(|report| report.id == "pi")
        .expect("内置 pi 插件的报告");
    assert_eq!(pi.status, ProjectionStatus::Failed);
    let logs = window.lines();
    assert!(
        logs.iter()
            .any(|line| { line.contains("plugin projection failed") && line.contains("id=pi") }),
        "逐插件的失败要按插件留下 id 与原因：{logs:?}"
    );
}

/// 禁用 Provider 不参与投影（#94）：经服务层入口 `apply_providers` 走真实链路
/// （`Store::enabled_providers` → 插值 → `write_providers`）。先投影一次留下
/// 条目，再禁用并重新投影，该条目连同其 api_key 一并从 models.json 消失。
///
/// 这条用例此前住在命令层，自己调 `select_enabled_providers` 再把结果喂给
/// `write_providers`——测的是那个自由函数，不是生产组合（复核的变异测试：
/// 把 `enabled_providers` 改成放行禁用项，201 个测试仍全绿）。现在 provider
/// 真存进 store，筛选规则被真正执行。
#[test]
fn apply_providers_skips_a_disabled_provider_through_the_real_path() {
    let home = temp_home();
    // 旧配置（明文仍在文件里）：写路径不再接受明文，故这类凭证只能从旧
    // 配置读入——启动迁移（#147）把它们换进密钥链，投影再取回真值。
    fs::create_dir_all(home.path().join(".maestro")).unwrap();
    fs::write(
        home.path().join(".maestro").join("config.json"),
        r#"{
            "version": 1,
            "providers": {
                "gateway": {
                    "base_url": {"openai-completions": "https://api.example.com/v1"},
                    "api_key": "sk-gateway"
                },
                "offline": {
                    "base_url": {"openai-completions": "https://offline.example.com/v1"},
                    "api_key": "sk-disabled-must-not-leak"
                }
            }
        }"#,
    )
    .unwrap();
    let store = store_at(home.path());
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let models_path = home.path().join(".pi").join("agent").join("models.json");
    let first = service.apply_providers(&store, &store).unwrap();
    let pi = plugin_outcome(&first, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&models_path).unwrap()).unwrap();
    assert_eq!(
        written["providers"]["offline"]["baseUrl"], "https://offline.example.com/v1",
        "禁用前该条目应已投影"
    );

    store
        .with_write(|s| s.set_provider_enabled("offline", false))
        .unwrap();
    let second = service.apply_providers(&store, &store).unwrap();
    let pi = plugin_outcome(&second, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let raw = fs::read_to_string(&models_path).unwrap();
    let written: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        written["providers"]["gateway"]["baseUrl"], "https://api.example.com/v1",
        "启用项照常投影"
    );
    assert!(
        written["providers"].get("offline").is_none(),
        "禁用后该条目应从投影中移除：{written}"
    );
    assert!(!raw.contains("sk-disabled-must-not-leak"));
}

/// 投影路径只经端口读配置（#141 I-1）：内存替身跑通一次完整投影，
/// 配置存储一侧全程不落文件——家目录里没有 config.json。
///
/// 这条用例是 I-1 的验收：服务层不再直连 `AppStore`，故「造一份真配置再投影」
/// 不再是前提。Provider 与变量表都在内存里，投影读到的就是它们。
#[test]
fn apply_providers_projects_from_an_in_memory_store_without_writing_the_config_file() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = stub_service(home.path(), https_stub("pi2"));
    // 端点里的占位符由内存替身提供的变量表解析：投影读到的 Provider 与变量
    // 都来自替身，没有一份真配置参与。
    let store = MemoryStore::new()
        .with_providers(BTreeMap::from([(
            "gateway".to_owned(),
            Provider {
                base_url: BTreeMap::from([(
                    Protocol::OpenaiCompletions,
                    "https://${HOST}/v1".to_owned(),
                )]),
                ..Provider::default()
            },
        )]))
        .with_variables(Variables::from([(
            "HOST".to_owned(),
            "api.example.com".to_owned(),
        )]));

    service.add_plugin(&store, MANIFEST_URL).unwrap();
    // 该 Provider 没配凭证：密钥链空着也不影响投影。
    let secrets = MemorySecrets::new();
    let reports = service.apply_providers(&store, &secrets).unwrap();

    let pi2 = plugin_outcome(&reports, "pi2");
    assert_eq!(pi2.status, ProjectionStatus::Applied, "{:?}", pi2.reason);
    let models_path = home.path().join(".pi2").join("agent").join("models.json");
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&models_path).unwrap()).unwrap();
    assert_eq!(
        written["providers"]["gateway"]["baseUrl"], "https://api.example.com/v1",
        "投影的 Provider 来自内存替身"
    );
    assert!(
        !home.path().join(".maestro").join("config.json").exists(),
        "配置存储不该落盘：内存替身全程没碰文件系统"
    );
}

/// 投影接缝（#146）：待投影 Provider 的密钥链条目不存在 → 整个 apply 失败。
///
/// 失败发生在逐插件流程**之前**：不产生逐插件报告，也不写出任何投影文件——
/// 工具侧绝不拿到一份缺密钥的配置。
#[test]
fn apply_providers_fails_the_whole_apply_when_the_referenced_secret_is_missing() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = test_service(home.path());
    let store = MemoryStore::new().with_providers(BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            enabled: true,
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            api_key: SecretText::referenced(SecretRef::for_provider("gateway").unwrap()),
            ..Provider::default()
        },
    )]));
    service.startup(&store).unwrap();

    // 链上没有这一条：取不到真值。
    let secrets = MemorySecrets::new();
    let err = service.apply_providers(&store, &secrets).unwrap_err();

    assert!(err.contains("gateway"), "错误要点名 Provider：{err}");
    assert!(err.contains("条目不存在"), "错误要说条目不存在：{err}");
    assert!(err.contains("重新设置"), "错误要请用户重新设置：{err}");
    assert!(
        !home
            .path()
            .join(".pi")
            .join("agent")
            .join("models.json")
            .exists(),
        "整体失败不进入逐插件流程：不该写出任何投影文件"
    );
}

/// 投影接缝（#146）：密钥链不可用 → 整个 apply 失败，且与「条目不存在」
/// 分得开——后者请用户重新设置，前者请用户修后端。两种病因给同样的处置，
/// 用户就不知道该做什么。
#[test]
fn apply_providers_fails_the_whole_apply_when_the_keychain_is_unavailable() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = test_service(home.path());
    let store = MemoryStore::new().with_providers(BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            enabled: true,
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            api_key: SecretText::referenced(SecretRef::for_provider("gateway").unwrap()),
            ..Provider::default()
        },
    )]));
    service.startup(&store).unwrap();

    // 密钥链不可用：读取失败（不是「没有这一条」）。
    let secrets = MemorySecrets::new();
    secrets.fail_next(
        SecretOp::Read,
        SecretError::Read {
            cause: SecretCause::Unavailable {
                reason: "没有可用的 Secret Service 会话".to_owned(),
            },
        },
    );

    let err = service.apply_providers(&store, &secrets).unwrap_err();

    assert!(err.contains("gateway"), "错误要点名 Provider：{err}");
    assert!(err.contains("密钥链不可用"), "错误要说密钥链不可用：{err}");
    assert!(
        !err.contains("重新设置"),
        "与「条目不存在，请重新设置」分得开：{err}"
    );
    assert!(
        !home
            .path()
            .join(".pi")
            .join("agent")
            .join("models.json")
            .exists(),
        "整体失败不进入逐插件流程：不该写出任何投影文件"
    );
}

/// 投影接缝（#146）：解析出的真值进入**真实内置 pi 组件**的投影结果。
///
/// 插件收到的是明文（WIT 合同不变），密钥引用绝不以 URI 形式进插件——插件
/// 会把 `secret://…` 当成 API Key 用。
#[test]
fn apply_providers_projects_the_resolved_plaintext_into_the_real_pi_plugin() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = test_service(home.path());
    let store = MemoryStore::new().with_providers(BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            enabled: true,
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            api_key: SecretText::referenced(SecretRef::for_provider("gateway").unwrap()),
            ..Provider::default()
        },
    )]));
    service.startup(&store).unwrap();

    // 链上有这一条：真值是 canary。
    let canary = "sk-canary-4b7e-do-not-leak";
    let secrets = MemorySecrets::new();
    secrets
        .set(&SecretRef::for_provider("gateway").unwrap(), canary)
        .unwrap();

    // 捕获窗口盖住整条解析路径：从密钥链取回真值与投影都在这段里。
    let window = crate::logging::capture::capture_window();
    let reports = service.apply_providers(&store, &secrets).unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let raw =
        fs::read_to_string(home.path().join(".pi").join("agent").join("models.json")).unwrap();
    let written: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        written["providers"]["gateway"]["apiKey"], canary,
        "插件收到的是从密钥链取回的明文"
    );
    assert!(!raw.contains("secret://"), "引用 URI 不得进插件产物：{raw}");
    assert_eq!(
        raw.matches(canary).count(),
        1,
        "真值只出现在它该出现的那一处：{raw}"
    );
    assert!(
        !window.lines().iter().any(|line| line.contains(canary)),
        "解析凭证的路径不得把明文写入日志"
    );
}

/// 内置插件 DeepSeek Harness 的完整链路（#150）：服务层启动时装上内置插件，
/// 「应用到工具」把 Provider 投影进 dsh 的 profile patch 与 harness home 的
/// `.env`。这一层同时覆盖内置装载、manifest 解析、插值、凭据取回与投影报告。
#[test]
fn apply_providers_projects_the_deepseek_harness_builtin_plugin() {
    use crate::provider::Protocol;

    let home = temp_home();
    // 内置插件 DeepSeek Harness 写 ~/.dsh/profiles/<profile>/：插件自己不建
    // profile 目录（免得留半成品），故这里备好默认 profile。
    fs::create_dir_all(home.path().join(".dsh").join("profiles").join("web")).unwrap();
    let service = test_service(home.path());
    let store = MemoryStore::new().with_providers(BTreeMap::from([(
        "gateway".to_owned(),
        Provider {
            enabled: true,
            base_url: BTreeMap::from([(
                Protocol::OpenaiCompletions,
                "https://api.example.com/v1".to_owned(),
            )]),
            api_key: SecretText::referenced(SecretRef::for_provider("gateway").unwrap()),
            models: vec![crate::provider::ModelEntry {
                id: "gpt-4o".to_owned(),
                display_name: Some("GPT-4o".to_owned()),
                ..crate::provider::ModelEntry::default()
            }],
            ..Provider::default()
        },
    )]));
    service.startup(&store).unwrap();

    // 链上有这一条：真值是 canary。
    let canary = "sk-canary-dsh-3c9e-do-not-leak";
    let secrets = MemorySecrets::new();
    secrets
        .set(&SecretRef::for_provider("gateway").unwrap(), canary)
        .unwrap();

    let window = crate::logging::capture::capture_window();
    let reports = service.apply_providers(&store, &secrets).unwrap();

    let dsh = plugin_outcome(&reports, "deepseek-harness");
    assert_eq!(dsh.status, ProjectionStatus::Applied, "{:?}", dsh.reason);
    assert_eq!(
        dsh.files,
        vec![
            home.path()
                .join(".dsh")
                .join("profiles")
                .join("web")
                .join("cordis.patch.yml")
                .display()
                .to_string(),
            home.path().join(".dsh").join(".env").display().to_string(),
        ],
        "报告里要看到本次写入的两个文件，patch 在前（界面「打开文件」打开它）"
    );

    let patch = fs::read_to_string(
        home.path()
            .join(".dsh")
            .join("profiles")
            .join("web")
            .join("cordis.patch.yml"),
    )
    .unwrap();
    assert!(patch.contains("id: llm-pi-ai"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
    assert!(patch.contains("api: openai-completions"), "{patch}");
    assert!(
        patch.contains("baseURL: https://api.example.com/v1"),
        "{patch}"
    );
    assert!(patch.contains("apiKeyEnv: MAESTRO_GATEWAY"), "{patch}");
    assert!(patch.contains("- id: gpt-4o"), "{patch}");
    assert!(
        !patch.contains("secret://"),
        "引用 URI 不得进插件产物：{patch}"
    );

    let env = fs::read_to_string(home.path().join(".dsh").join(".env")).unwrap();
    assert!(env.contains("MAESTRO_GATEWAY='"), "{env}");
    assert!(env.contains(canary), "真值写进 .env：{env}");
    assert!(!env.contains("secret://"), "引用 URI 不得进插件产物：{env}");
    assert!(
        !window.lines().iter().any(|line| line.contains(canary)),
        "明文不进日志：{:?}",
        window.lines()
    );
}

/// 投影接缝（#146）：禁用与零端点的 Provider **不需要密钥**，也不该因密钥
/// 问题阻塞「应用到工具」。
///
/// 禁用的压根不参与投影；零端点的本来就会被插件映射跳过。两者都不该去问
/// 密钥链——问了就会把「没配密钥」变成一次整体失败。
#[test]
fn apply_providers_does_not_need_secrets_for_disabled_or_endpoint_less_providers() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = test_service(home.path());
    let store = MemoryStore::new().with_providers(BTreeMap::from([
        (
            "disabled".to_owned(),
            Provider {
                enabled: false,
                base_url: BTreeMap::from([(
                    Protocol::OpenaiCompletions,
                    "https://disabled.example.com/v1".to_owned(),
                )]),
                api_key: SecretText::referenced(SecretRef::for_provider("disabled").unwrap()),
                ..Provider::default()
            },
        ),
        (
            "no-endpoint".to_owned(),
            Provider {
                enabled: true,
                api_key: SecretText::referenced(SecretRef::for_provider("no-endpoint").unwrap()),
                ..Provider::default()
            },
        ),
    ]));
    service.startup(&store).unwrap();

    // 链上什么都没有：任何一次读取都会让整体失败。
    let secrets = MemorySecrets::new();

    let reports = service.apply_providers(&store, &secrets).unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    assert!(
        secrets.calls().is_empty(),
        "这两个 Provider 不该去问密钥链：{:?}",
        secrets.calls()
    );
    let written: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".pi").join("agent").join("models.json")).unwrap(),
    )
    .unwrap();
    assert!(
        written["providers"].get("disabled").is_none(),
        "禁用的 Provider 不参与投影：{written}"
    );
    assert!(
        written["providers"].get("no-endpoint").is_none(),
        "零端点的 Provider 被跳过：{written}"
    );
}

/// 生产接线（#146）：配置里只有引用、真值在密钥链里时，「应用到工具」经
/// 配置存储实现的 `SecretSource` 取回真值，插件收到的是明文。
///
/// 这是真配置的形状：配置文件里没有明文，密钥链里才有。
#[test]
fn apply_providers_resolves_the_secret_through_the_config_store_keychain_handle() {
    let home = temp_home();
    fs::create_dir_all(home.path().join(".maestro")).unwrap();
    fs::write(
        home.path().join(".maestro").join("config.json"),
        r#"{
            "version": 2,
            "providers": {
                "gateway": {
                    "base_url": {"openai-completions": "https://api.example.com/v1"},
                    "api_key": "secret://io.github.xezzon.agent-maestro/provider/gateway/api_key"
                }
            }
        }"#,
    )
    .unwrap();
    let (store, secrets) = store_with_secrets(home.path());
    secrets
        .set(
            &SecretRef::for_provider("gateway").unwrap(),
            "sk-from-the-keychain",
        )
        .unwrap();
    let service = test_service(home.path());
    service.startup(&store).unwrap();

    let reports = service.apply_providers(&store, &store).unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    let raw =
        fs::read_to_string(home.path().join(".pi").join("agent").join("models.json")).unwrap();
    let written: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        written["providers"]["gateway"]["apiKey"], "sk-from-the-keychain",
        "插件收到的是从密钥链取回的明文"
    );
    assert!(!raw.contains("secret://"), "引用 URI 不得进插件产物：{raw}");
}

/// 投影接缝（#146）：端点**插值后**为空的 Provider 本来就会被插件映射跳过，
/// 不该被要求提供密钥——一条用不上的密钥不该把整个「应用到工具」拦下来。
///
/// 判据与插件映射同一条规则（空串即未配置，ADR 0015）：`${EMPTY}` 插值成空串
/// 的端点按未配置处理，那个 Provider 被跳过。
#[test]
fn apply_providers_does_not_need_secrets_for_a_provider_whose_endpoint_interpolates_to_empty() {
    use crate::provider::Protocol;

    let home = temp_home();
    let service = test_service(home.path());
    let store = MemoryStore::new()
        .with_providers(BTreeMap::from([(
            "gateway".to_owned(),
            Provider {
                enabled: true,
                base_url: BTreeMap::from([(Protocol::OpenaiCompletions, "${EMPTY}".to_owned())]),
                api_key: SecretText::referenced(SecretRef::for_provider("gateway").unwrap()),
                ..Provider::default()
            },
        )]))
        .with_variables(Variables::from([("EMPTY".to_owned(), String::new())]));
    service.startup(&store).unwrap();

    // 链上什么都没有：这个 Provider 用不上密钥，缺了也不该拦住投影。
    let secrets = MemorySecrets::new();

    let reports = service.apply_providers(&store, &secrets).unwrap();

    let pi = plugin_outcome(&reports, "pi");
    assert_eq!(pi.status, ProjectionStatus::Applied, "{:?}", pi.reason);
    assert!(
        secrets.calls().is_empty(),
        "被跳过的 Provider 不该去问密钥链：{:?}",
        secrets.calls()
    );
    assert_eq!(pi.skipped.len(), 1, "该 Provider 按未配置端点跳过");
    assert_eq!(pi.skipped[0].slug, "gateway");
}

/// 密钥判据看**每个插件**的变量覆盖（#146）：全局插值为空、某插件覆盖成
/// 非空时，那个插件仍会投影这个 Provider——密钥因此必须解析出来。
///
/// 只按全局表判会漏掉它：插件静默拿到一份缺密钥的配置。
#[test]
fn apply_providers_resolves_a_secret_when_a_plugin_override_makes_the_endpoint_non_empty() {
    use crate::provider::{Protocol, ProviderWrite};

    let home = temp_home();
    let (store, secrets) = store_with_secrets(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));
    service.startup(&store).unwrap();
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    store
        .with_write(|s| {
            s.set_variables(Variables::from([("GATEWAY_URL".to_owned(), String::new())]))
        })
        .unwrap();
    let canary = "sk-canary-a7d2-override";
    store
        .with_write(|s| {
            s.create_provider(
                "gateway",
                ProviderWrite::overwrite(
                    Provider {
                        base_url: BTreeMap::from([(
                            Protocol::OpenaiCompletions,
                            "${GATEWAY_URL}".to_owned(),
                        )]),
                        ..Provider::default()
                    },
                    canary.to_owned(),
                ),
            )
        })
        .unwrap();
    // 只有 pi2 把这个变量覆盖成非空。
    service
        .set_config(
            &store,
            MANIFEST_URL,
            &PluginConfig {
                variables: BTreeMap::from([(
                    "GATEWAY_URL".to_owned(),
                    "https://api.example.com/v1".to_owned(),
                )]),
                form: None,
            },
        )
        .unwrap();

    let reports = service.apply_providers(&store, secrets.as_ref()).unwrap();

    let pi2 = plugin_outcome(&reports, "pi2");
    assert_eq!(pi2.status, ProjectionStatus::Applied, "{:?}", pi2.reason);
    let written: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".pi2").join("agent").join("models.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        written["providers"]["gateway"]["baseUrl"], "https://api.example.com/v1",
        "插件覆盖把这个 Provider 投影出去了"
    );
    assert_eq!(
        written["providers"]["gateway"]["apiKey"], canary,
        "被投影的 Provider 必须拿到密钥，绝不静默投影成 none"
    );
    assert_eq!(
        plugin_outcome(&reports, "pi").skipped[0].slug,
        "gateway",
        "未覆盖的插件按未配置端点跳过"
    );
}

/// 反向（#146）：全局端点非空、但**每个**插件都覆盖成空——没有任何插件会
/// 投影它，缺密钥就不该拦住「应用到工具」。
#[test]
fn apply_providers_does_not_need_secrets_when_every_plugin_overrides_the_endpoint_empty() {
    let home = temp_home();
    fs::create_dir_all(home.path().join(".maestro")).unwrap();
    fs::write(
        home.path().join(".maestro").join("config.json"),
        r#"{
            "version": 2,
            "variables": { "GATEWAY_URL": "https://api.example.com/v1" },
            "providers": {
                "gateway": {
                    "base_url": {"openai-completions": "${GATEWAY_URL}"},
                    "api_key": "secret://io.github.xezzon.agent-maestro/provider/gateway/api_key"
                }
            }
        }"#,
    )
    .unwrap();
    let (store, secrets) = store_with_secrets(home.path());
    let service = stub_service(home.path(), https_stub("pi2"));
    service.startup(&store).unwrap();
    service.add_plugin(&store, MANIFEST_URL).unwrap();
    // 每个已加载插件都把端点覆盖成空：没有插件会投影它。
    let sources = builtin::BUILTINS
        .iter()
        .map(builtin::BuiltinPlugin::source)
        .chain(std::iter::once(MANIFEST_URL.to_owned()));
    for source in sources {
        service
            .set_config(
                &store,
                &source,
                &PluginConfig {
                    variables: BTreeMap::from([("GATEWAY_URL".to_owned(), String::new())]),
                    form: None,
                },
            )
            .unwrap();
    }

    // 链上什么都没有：一旦有人去解析就会整体失败。
    let reports = service.apply_providers(&store, secrets.as_ref()).unwrap();

    assert!(
        secrets.calls().is_empty(),
        "没有插件投影它，就不该去问密钥链：{:?}",
        secrets.calls()
    );
    assert_eq!(
        plugin_outcome(&reports, "pi").status,
        ProjectionStatus::Applied
    );
    assert_eq!(
        plugin_outcome(&reports, "pi2").status,
        ProjectionStatus::Applied
    );
}

/// 替身遵守它实现的那份端口契约（#141 R3）：条目不存在时 `delete_plugin`
/// 返回 `Ok(None)`，与 `AppStore` 的适配一致；服务层据此把二次移除当幂等成功。
#[test]
fn memory_store_delete_plugin_is_idempotent_like_the_port_contract() {
    use super::ports::PluginEntries;

    let store = MemoryStore::new();
    let entry = PluginEntry {
        source: MANIFEST_URL.to_owned(),
        enabled: true,
        id: "pi2".to_owned(),
    };
    store.add_plugin(&entry).unwrap();

    assert_eq!(
        store.delete_plugin(MANIFEST_URL).unwrap(),
        Some(entry),
        "首次删除返回被删的那一条"
    );
    assert_eq!(
        store.delete_plugin(MANIFEST_URL).unwrap(),
        None,
        "条目已不存在即 None（幂等），不得折成错误"
    );
}

/// 结果行携带的逐插件状态摘要（ADR 0008）：有插件时逐项 `id:status`；没有
/// 插件时不带上下文——成功行因此不留尾随的冒号与空格。
#[test]
fn apply_summary_lists_each_plugin_status() {
    assert_eq!(apply_summary(&[]), None, "没有插件即没有上下文");

    let outcome = |id: &str, status: ProjectionStatus| PluginOutcome {
        id: id.to_owned(),
        status,
        files: Vec::new(),
        skipped: Vec::new(),
        reason: None,
    };
    let outcomes = vec![
        outcome("pi", ProjectionStatus::Applied),
        outcome("claude-code", ProjectionStatus::Failed),
    ];

    assert_eq!(
        apply_summary(&outcomes).as_deref(),
        Some("pi:applied claude-code:failed")
    );
}

/// 插件返回的路径必须是 config_dir 内的相对路径：绝对路径与 `..` 一律拒绝（fail-loud），
/// 它们是预开放目录之外的写入面，不得被回报成一次成功投影。
#[test]
fn project_files_rejects_paths_outside_the_config_dir() {
    let temp = tempfile::tempdir().unwrap();
    let config_dir = temp.path().join(".pi");
    let absolute = temp.path().join("outside.json").display().to_string();

    assert_eq!(
        project_files(&config_dir, vec!["agent/models.json".to_owned()]).unwrap(),
        vec![config_dir.join("agent/models.json").display().to_string()]
    );
    for file in [
        absolute.as_str(),
        "../outside.json",
        "agent/../../etc/passwd",
    ] {
        let err = project_files(&config_dir, vec![file.to_owned()]).unwrap_err();
        assert!(err.contains(file), "{file} 应被拒绝：{err}");
    }
}
