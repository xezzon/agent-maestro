//! DeepSeek Harness 内置插件的投影测试（执行层接缝）。
//!
//! 用**真实编译出的内置 wasm** 在临时 `config_dir`（`$HOME/.dsh`）里跑一次
//! 投影，然后读回磁盘上的两个文件：`profiles/<profile>/cordis.patch.yml` 与
//! `.env`。断言只落在外部行为上——文件的最终内容与失败原因。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::plugin::execution::testutil::loaded_plugin;
use crate::plugin::{build_engine, builtin};
use crate::provider::{ModelEntry, ModelLimit, Protocol, Provider};
use crate::secret::SecretText;

/// 插件 id 与它声明的写入面。
const PLUGIN_ID: &str = "deepseek-harness";
const CONFIG_DIR: &str = "$HOME/.dsh";

/// 临时 home：建好 `~/.dsh/profiles/web/`（插件自己不建 profile 目录）。
fn dsh_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".dsh").join("profiles").join("web")).unwrap();
    home
}

/// 一条 Provider：端点、协议选择、凭证、header 与模型。
fn provider(slug: &str, provider: Provider) -> (String, Provider) {
    (slug.to_owned(), provider)
}

/// 只有一个 openai 端点的 Provider。
fn openai_provider(url: &str) -> Provider {
    Provider {
        enabled: true,
        base_url: BTreeMap::from([(Protocol::OpenaiCompletions, url.to_owned())]),
        models: vec![ModelEntry {
            id: "gpt-4o".to_owned(),
            ..ModelEntry::default()
        }],
        ..Provider::default()
    }
}

/// 密钥表：Provider 里的明文即插件收到的真值。
fn secrets_of(providers: &BTreeMap<String, Provider>) -> crate::plugin::secrets::ResolvedSecrets {
    let mut secrets = crate::plugin::secrets::ResolvedSecrets::new();
    for (slug, provider) in providers {
        let key = match &provider.api_key {
            SecretText::Plaintext(value) => Some(value.clone()),
            _ => None,
        };
        secrets.insert(slug.clone(), key);
    }
    secrets
}

/// 在临时 home 里跑一次投影：返回写出的文件（相对 config_dir）。
fn project(
    home: &Path,
    providers: &BTreeMap<String, Provider>,
    form: Option<&str>,
) -> Result<Vec<String>, String> {
    let (plugin, _) = loaded_plugin(home, PLUGIN_ID, CONFIG_DIR, builtin::DEEPSEEK_HARNESS_WASM);
    let mut plugin = plugin
        .instantiate_component(&build_engine(), form.map(str::to_owned))
        .unwrap();
    plugin
        .write_provider(providers, &secrets_of(providers))
        .map(|(files, _)| files)
        .map_err(|e| e.to_string())
}

/// profile patch 的路径。
fn patch_path(home: &Path) -> PathBuf {
    home.join(".dsh")
        .join("profiles")
        .join("web")
        .join("cordis.patch.yml")
}

/// `.env` 的路径。
fn env_path(home: &Path) -> PathBuf {
    home.join(".dsh").join(".env")
}

/// 读回 profile patch 的内容。
fn patch_text(home: &Path) -> String {
    fs::read_to_string(patch_path(home)).unwrap()
}

/// 读回 `.env` 的内容。
fn env_text(home: &Path) -> String {
    fs::read_to_string(env_path(home)).unwrap()
}

/// openai 与 anthropic 两条路由各投影成一条 provider 条目。
///
/// 断言的是文件内容：协议、端点、展示名与模型都在，`.env` 里落着凭据变量。
#[test]
fn projects_openai_and_anthropic_routes_into_the_profile_patch() {
    let home = dsh_home();
    let providers = BTreeMap::from([
        provider(
            "gateway",
            Provider {
                api_key: SecretText::Plaintext("sk-openai".to_owned()),
                base_url: BTreeMap::from([(
                    Protocol::OpenaiCompletions,
                    "https://api.example.com/v1".to_owned(),
                )]),
                models: vec![ModelEntry {
                    id: "gpt-4o".to_owned(),
                    display_name: Some("GPT-4o".to_owned()),
                    ..ModelEntry::default()
                }],
                ..Provider::default()
            },
        ),
        provider(
            "claude",
            Provider {
                api_key: SecretText::Plaintext("sk-anthropic".to_owned()),
                base_url: BTreeMap::from([(
                    Protocol::AnthropicMessages,
                    "https://anthropic.example.com".to_owned(),
                )]),
                models: vec![ModelEntry {
                    id: "claude-sonnet".to_owned(),
                    ..ModelEntry::default()
                }],
                ..Provider::default()
            },
        ),
    ]);

    let files = project(home.path(), &providers, None).unwrap();

    assert_eq!(
        files,
        vec![
            "profiles/web/cordis.patch.yml".to_owned(),
            ".env".to_owned()
        ],
        "两个文件都要写，patch 在前（界面「打开文件」打开它）"
    );
    let patch = patch_text(home.path());
    assert!(patch.contains("id: llm-pi-ai"), "{patch}");
    assert!(
        patch.contains("name: '@deepseek-ai/dsh-llm-pi-ai'"),
        "{patch}"
    );
    assert!(patch.contains("maestro-gateway:"), "{patch}");
    assert!(patch.contains("api: openai-completions"), "{patch}");
    assert!(
        patch.contains("baseURL: https://api.example.com/v1"),
        "{patch}"
    );
    assert!(patch.contains("displayName: gateway"), "{patch}");
    assert!(patch.contains("maestro-claude:"), "{patch}");
    assert!(patch.contains("api: anthropic-messages"), "{patch}");
    assert!(
        patch.contains("baseURL: https://anthropic.example.com"),
        "{patch}"
    );
    assert!(patch.contains("apiKeyEnv: MAESTRO_GATEWAY"), "{patch}");
    assert!(patch.contains("apiKeyEnv: MAESTRO_CLAUDE"), "{patch}");
    assert!(patch.contains("- id: gpt-4o"), "{patch}");
    assert!(patch.contains("name: GPT-4o"), "{patch}");

    let env = env_text(home.path());
    assert!(env.contains("MAESTRO_GATEWAY='sk-openai'"), "{env}");
    assert!(env.contains("MAESTRO_CLAUDE='sk-anthropic'"), "{env}");
}

/// 双端点时只投影一个：默认优先 openai-completions，界面选了 anthropic
/// 就用 anthropic（ADR 0016 的兜底链）。
///
/// 被弃用的端点只记一条应用日志（不进投影报告），日志里没有 URL。
#[test]
fn projects_one_endpoint_when_both_are_configured() {
    let window = crate::logging::capture::capture_window();
    let home = dsh_home();
    let mut both = openai_provider("https://api.example.com/v1");
    both.base_url.insert(
        Protocol::AnthropicMessages,
        "https://anthropic.example.com".to_owned(),
    );
    let providers = BTreeMap::from([provider("gateway", both)]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("api: openai-completions"), "{patch}");
    assert!(
        !patch.contains("api: anthropic-messages"),
        "未被选中的端点不投影：{patch}"
    );
    assert!(
        patch.contains("baseURL: https://api.example.com/v1"),
        "{patch}"
    );
    let logs = window.lines();
    assert!(
        logs.iter()
            .any(|line| line.contains("[plugin deepseek-harness log]")
                && line.contains("anthropic-messages")),
        "被弃用的端点记一条日志：{logs:?}"
    );
    assert!(
        !logs
            .iter()
            .any(|line| line.contains("https://anthropic.example.com")),
        "日志里不出现端点 URL：{logs:?}"
    );

    // 选了 anthropic 就用 anthropic 的端点。
    let home = dsh_home();
    let mut chosen = openai_provider("https://api.example.com/v1");
    chosen.base_url.insert(
        Protocol::AnthropicMessages,
        "https://anthropic.example.com".to_owned(),
    );
    chosen.selected_protocol = Some(Protocol::AnthropicMessages);
    let providers = BTreeMap::from([provider("gateway", chosen)]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("api: anthropic-messages"), "{patch}");
    assert!(
        patch.contains("baseURL: https://anthropic.example.com"),
        "{patch}"
    );
}

/// 模型上限与显示名一并投影；未设置的项省略（交给 dsh 的默认值）。
///
/// `limit.max_input` 在 dsh 没有对应字段，不投影。
#[test]
fn projects_model_limits_and_omits_the_unset_ones() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.models = vec![
        ModelEntry {
            id: "gpt-4o".to_owned(),
            display_name: Some("GPT-4o".to_owned()),
            limit: ModelLimit {
                context_window: Some(128_000),
                max_input: Some(120_000),
                max_output: Some(16_384),
            },
            ..ModelEntry::default()
        },
        ModelEntry {
            id: "o3".to_owned(),
            ..ModelEntry::default()
        },
    ];
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("contextWindow: 128000"), "{patch}");
    assert!(patch.contains("maxTokens: 16384"), "{patch}");
    assert!(
        !patch.contains("maxInput"),
        "max_input 在 dsh 没有对应字段：{patch}"
    );
    assert!(
        !patch.contains("contextWindow: 0") && !patch.contains("maxTokens: 0"),
        "未设置即省略：{patch}"
    );
    // 第二个模型只有 id：没有 name / contextWindow / maxTokens。
    let o3 = patch
        .split("- id: o3")
        .nth(1)
        .map(|tail| tail.lines().take(3).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    assert!(!o3.contains("name:"), "{o3}");
    assert!(!o3.contains("contextWindow"), "{o3}");
    assert!(!o3.contains("maxTokens"), "{o3}");
}

/// 自定义 header 投影成 provider 级 `headers`；没有 header 时整段省略。
#[test]
fn projects_custom_headers_and_omits_the_section_when_there_are_none() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.custom_header = BTreeMap::from([
        ("X-Alpha".to_owned(), "a".to_owned()),
        ("X-Zeta".to_owned(), "z".to_owned()),
    ]);
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("headers:"), "{patch}");
    assert!(patch.contains("X-Alpha: a"), "{patch}");
    assert!(patch.contains("X-Zeta: z"), "{patch}");

    let home = dsh_home();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(
        !patch.contains("headers:"),
        "没有 header 时整段省略：{patch}"
    );
}

/// API Key 为空：不写凭据变量，也不写 `apiKeyEnv`（本地网关没有凭证）。
#[test]
fn writes_no_api_key_variable_for_a_provider_without_an_api_key() {
    let home = dsh_home();
    let providers = BTreeMap::from([provider(
        "local",
        openai_provider("http://localhost:11434/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(!patch.contains("apiKeyEnv"), "{patch}");
    let env = env_text(home.path());
    assert!(!env.contains("MAESTRO_LOCAL"), "{env}");
}

/// API Key 里的 `+ / =` 等字符按 `.env` 规则单引号包裹，原样读回。
#[test]
fn quotes_the_api_key_so_that_the_env_file_reads_it_back_verbatim() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk+a/b=c=d".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(
        env.contains("MAESTRO_GATEWAY='sk+a/b=c=d'"),
        "值单引号包裹：{env}"
    );
}

/// 模型列表为空的 Provider 被跳过（记一条 warning），其余 Provider 照常投影：
/// 一条 Provider 配漏了模型不该拖垮整次投影。
#[test]
fn skips_a_provider_without_models_and_projects_the_others() {
    let window = crate::logging::capture::capture_window();
    let home = dsh_home();
    let mut empty = openai_provider("https://empty.example.com/v1");
    empty.models = Vec::new();
    let providers = BTreeMap::from([
        provider("empty", empty),
        provider("gateway", openai_provider("https://api.example.com/v1")),
    ]);

    let files = project(home.path(), &providers, None).unwrap();

    assert_eq!(files.len(), 2, "投影仍算成功：{files:?}");
    let patch = patch_text(home.path());
    assert!(!patch.contains("maestro-empty:"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
    let logs = window.lines();
    assert!(
        logs.iter()
            .any(|line| line.contains("[plugin deepseek-harness log]")
                && line.contains("empty")
                && line.contains("WARN")),
        "被跳过的 Provider 记一条 warning：{logs:?}"
    );
}

/// `.env` 是用户文件：只增删 `MAESTRO_` 前缀的行，其余行、注释与顺序原样保留。
#[test]
fn merges_the_env_file_and_keeps_the_other_lines() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "# my own variables\nFOO=bar\nMAESTRO_STALE='old'\nBAZ=qux\n",
    )
    .unwrap();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(env.contains("# my own variables"), "{env}");
    assert!(env.contains("FOO=bar"), "{env}");
    assert!(env.contains("BAZ=qux"), "{env}");
    assert!(env.contains("MAESTRO_GATEWAY='sk-new'"), "{env}");
    assert!(
        !env.contains("MAESTRO_STALE"),
        "旧的受管变量要被清掉：{env}"
    );
    assert!(
        env.find("FOO=bar") < env.find("BAZ=qux"),
        "其余行的相对顺序不变：{env}"
    );
}

/// 已删除的 Provider不留残渣：provider 条目与凭据变量一起消失。
#[test]
fn removes_the_entries_of_providers_that_are_gone() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);
    project(home.path(), &providers, None).unwrap();
    assert!(patch_text(home.path()).contains("maestro-gateway:"));

    // 只剩另一个 Provider：gateway 的条目与变量都该消失。
    let providers = BTreeMap::from([provider(
        "other",
        openai_provider("https://other.example.com/v1"),
    )]);
    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(!patch.contains("maestro-gateway:"), "{patch}");
    assert!(patch.contains("maestro-other:"), "{patch}");
    let env = env_text(home.path());
    assert!(!env.contains("MAESTRO_GATEWAY"), "{env}");
}

/// 零 Provider：清空受管的键与变量，但保留 `llm-pi-ai` 条目与 `providers` 段。
#[test]
fn clears_the_managed_entries_when_there_are_no_providers() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);
    project(home.path(), &providers, None).unwrap();

    project(home.path(), &BTreeMap::new(), None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("id: llm-pi-ai"), "条目保留：{patch}");
    assert!(patch.contains("providers:"), "providers 段保留：{patch}");
    assert!(!patch.contains("maestro-gateway:"), "{patch}");
    let env = env_text(home.path());
    assert!(!env.contains("MAESTRO_GATEWAY"), "{env}");
}

/// patch 文件是用户文件：别的 patch 条目、文件注释与 `providers` 之外的
/// config 键都原样保留。
#[test]
fn keeps_the_other_patch_entries_and_the_comments() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "# my patch layer\n- insert:\n    - id: my-tool\n      name: './src/my-tool.ts'\n      config:\n        greeting: 'Hi there'\n\n- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    retryPolicy:\n      mode: normal\n    providers:\n      openai:\n        apiKeyEnv: OPENAI_API_KEY\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("# my patch layer"), "注释保留：{patch}");
    assert!(patch.contains("id: my-tool"), "别的条目保留：{patch}");
    assert!(patch.contains("greeting: 'Hi there'"), "{patch}");
    assert!(
        patch.contains("retryPolicy:"),
        "同一条目里别的 config 键保留：{patch}"
    );
    assert!(
        patch.contains("openai:"),
        "用户自己写的 provider 保留：{patch}"
    );
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// 空的 patch 模板（dsh 新建 profile 时可能是 `[]`）：插入完整条目，
/// 数组之外的注释原样保留。
#[test]
fn inserts_the_entry_into_an_empty_patch_template() {
    let home = dsh_home();
    fs::write(patch_path(home.path()), "# my patch layer\n[]\n").unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("# my patch layer"), "注释保留：{patch}");
    assert!(patch.contains("id: llm-pi-ai"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// `providers` 段只剩本插件的条目时整段重写成块式 YAML：历史遗留的 flow
/// 写法（空的 `{}`，或被早期版本写成内联 JSON 的段）不该一直沿用。
#[test]
fn rewrites_a_managed_only_flow_providers_section_as_block_yaml() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers: {}\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);
    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("providers:\n"), "块式写法：{patch}");
    assert!(!patch.contains("providers: {"), "不再是内联 flow：{patch}");
    assert!(patch.contains("maestro-gateway:\n"), "{patch}");

    // 旧版本写出的 flow 段（里面只有 maestro- 条目）同样重写，旧条目被清掉。
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers: { maestro-old: { displayName: old, api: openai-completions, baseURL: https://old.example.com/v1, models: [{ id: old }] } }\n",
    )
    .unwrap();
    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("providers:\n"), "块式写法：{patch}");
    assert!(!patch.contains("providers: {"), "不再是内联 flow：{patch}");
    assert!(!patch.contains("maestro-old:"), "旧条目清掉：{patch}");
    assert!(patch.contains("maestro-gateway:\n"), "{patch}");
}

/// 只有注释、还没有任何条目的 patch 文件：注释原样保留，条目追加在后面。
#[test]
fn appends_the_entry_to_a_comment_only_patch_file() {
    let home = dsh_home();
    let original = "# my patch layer\n";
    fs::write(patch_path(home.path()), original).unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.starts_with(original), "注释原样保留：{patch}");
    assert!(patch.contains("id: llm-pi-ai"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// 插件表单里的 `profile` 字段决定写哪个 profile（默认 `web`）。
#[test]
fn projects_into_the_profile_named_in_the_plugin_form() {
    let home = dsh_home();
    fs::create_dir_all(home.path().join(".dsh").join("profiles").join("cli")).unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let files = project(home.path(), &providers, Some(r#"{"profile":"cli"}"#)).unwrap();

    assert_eq!(
        files,
        vec![
            "profiles/cli/cordis.patch.yml".to_owned(),
            ".env".to_owned()
        ]
    );
    assert!(
        home.path()
            .join(".dsh")
            .join("profiles")
            .join("cli")
            .join("cordis.patch.yml")
            .exists(),
        "写进表单指定的 profile"
    );
    assert!(
        !home
            .path()
            .join(".dsh")
            .join("profiles")
            .join("web")
            .join("cordis.patch.yml")
            .exists(),
        "默认 profile 不该被写"
    );
}

/// profile 名不合法即失败：路径分隔符、`..` 与空白都不接受。
#[test]
fn fails_when_the_profile_name_in_the_form_is_invalid() {
    for name in ["../evil", "a/b", "a b", ".."] {
        let home = dsh_home();
        let providers = BTreeMap::from([provider(
            "gateway",
            openai_provider("https://api.example.com/v1"),
        )]);

        let err = project(
            home.path(),
            &providers,
            Some(&format!(r#"{{"profile":"{name}"}}"#)),
        )
        .unwrap_err();

        assert!(err.contains("不是合法名字"), "{name}: {err}");
        assert!(
            !home.path().join(".dsh").join(".env").exists(),
            "{name}: 失败时不碰任何文件"
        );
    }
}

/// `node_modules` 是 dsh 在 `profiles/` 下的模块拦截层，不能当 profile：
/// 表单填它会明确报错，且不创建目录。
#[test]
fn rejects_the_reserved_node_modules_profile() {
    let home = tempfile::tempdir().unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let err = project(
        home.path(),
        &providers,
        Some(r#"{"profile":"node_modules"}"#),
    )
    .unwrap_err();

    assert!(err.contains("保留目录"), "{err}");
    assert!(
        !home.path().join(".dsh").join("profiles").exists(),
        "保留名不创建目录"
    );
    assert!(
        !home.path().join(".dsh").join(".env").exists(),
        "失败时不碰任何文件"
    );
}

/// `llm-pi-ai` 条目的结构不符预期即失败，文件不被覆盖。
///
/// `config` 不是映射时，插件不重建它——那会静默改写用户写坏的内容。
#[test]
fn fails_without_writing_when_the_entry_shape_is_unexpected() {
    let home = dsh_home();
    let broken =
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config: 'not a mapping'\n";
    fs::write(patch_path(home.path()), broken).unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let err = project(home.path(), &providers, None).unwrap_err();

    assert!(err.contains("config 不是映射"), "{err}");
    assert_eq!(patch_text(home.path()), broken, "文件不被覆盖");
    assert!(
        !env_path(home.path()).exists(),
        "失败时不碰任何文件：.env 不该被写出来"
    );
}

/// `profiles/` 已存在但目标 profile 不存在即失败：原因点名 profile，并列出
/// 实际存在的 profile（防止表单把名字写错）。这种情况不替用户新建 profile。
#[test]
fn fails_when_the_profile_dir_is_missing() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".dsh").join("profiles").join("other")).unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let err = project(home.path(), &providers, None).unwrap_err();

    assert!(err.contains("profile「web」不存在"), "{err}");
    assert!(err.contains("other"), "原因要列出可用的 profile：{err}");
    assert!(
        !home
            .path()
            .join(".dsh")
            .join("profiles")
            .join("web")
            .exists(),
        "profiles/ 已存在时不替用户新建 profile"
    );
    assert!(
        !home.path().join(".dsh").join(".env").exists(),
        "失败时不碰任何文件"
    );
}

/// patch 文件不是合法 YAML 即失败，文件不被覆盖。
#[test]
fn fails_without_writing_when_the_patch_file_is_not_valid_yaml() {
    let home = dsh_home();
    let broken = "key: [unclosed\n";
    fs::write(patch_path(home.path()), broken).unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let err = project(home.path(), &providers, None).unwrap_err();

    assert!(err.contains("不是合法 YAML"), "{err}");
    assert_eq!(patch_text(home.path()), broken, "文件不被覆盖");
    assert!(
        !env_path(home.path()).exists(),
        "失败时不碰任何文件：.env 不该被写出来"
    );
}

/// 两条 slug 派生到同一个 route id 即整体失败，并点名两个 slug。
#[test]
fn fails_when_two_slugs_derive_the_same_route_id() {
    let home = dsh_home();
    let mut hyphen = openai_provider("https://api.example.com/v1");
    hyphen.api_key = SecretText::Plaintext("sk-a".to_owned());
    let mut underscore = openai_provider("https://other.example.com/v1");
    underscore.api_key = SecretText::Plaintext("sk-b".to_owned());
    let providers = BTreeMap::from([
        provider("my-gateway", hyphen),
        provider("my_gateway", underscore),
    ]);

    let err = project(home.path(), &providers, None).unwrap_err();

    assert!(err.contains("maestro-my-gateway"), "{err}");
    assert!(err.contains("MAESTRO_MY_GATEWAY"), "{err}");
    assert!(err.contains("my-gateway"), "{err}");
    assert!(err.contains("my_gateway"), "{err}");
    assert!(!env_path(home.path()).exists(), "失败时不碰任何文件");
}

/// slug 里的 `_` 在 route id 里写作 `-`：dsh 的 route id 只允许
/// `[a-z][a-z0-9-]*`（ADR 0025），展示名仍是裸 slug。
#[test]
fn writes_the_underscore_of_a_slug_as_a_dash_in_the_route_id() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-plain".to_owned());
    let providers = BTreeMap::from([provider("my_gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("maestro-my-gateway:"), "{patch}");
    assert!(!patch.contains("maestro-my_gateway:"), "{patch}");
    assert!(patch.contains("displayName: my_gateway"), "{patch}");
    let env = env_text(home.path());
    assert!(env.contains("MAESTRO_MY_GATEWAY="), "{env}");
}

/// 凭证的明文只出现在 `.env` 里；引用 URI 与日志都不带它。
#[test]
fn never_writes_the_secret_reference_and_never_logs_the_plaintext_key() {
    let window = crate::logging::capture::capture_window();
    let home = dsh_home();
    let canary = "sk-canary-7f3a-do-not-leak";
    let mut gateway = openai_provider("https://api.example.com/v1");
    // 记录里是引用、真值在密钥链：插件只该看到明文。
    gateway.api_key =
        SecretText::referenced(crate::secret::SecretRef::for_provider("gateway").unwrap());
    let providers = BTreeMap::from([provider("gateway", gateway)]);
    let mut secrets = crate::plugin::secrets::ResolvedSecrets::new();
    secrets.insert("gateway".to_owned(), Some(canary.to_owned()));

    let (plugin, _) = loaded_plugin(
        home.path(),
        PLUGIN_ID,
        CONFIG_DIR,
        builtin::DEEPSEEK_HARNESS_WASM,
    );
    let mut plugin = plugin.instantiate_component(&build_engine(), None).unwrap();
    plugin.write_provider(&providers, &secrets).unwrap();

    let env = env_text(home.path());
    assert!(env.contains(canary), "明文写进 .env：{env}");
    assert!(!env.contains("secret://"), "引用 URI 不得落进产物：{env}");
    let patch = patch_text(home.path());
    assert!(!patch.contains(canary), "明文不进 patch：{patch}");
    assert!(!patch.contains("secret://"), "{patch}");
    let logs = window.lines();
    assert!(
        !logs.iter().any(|line| line.contains(canary)),
        "明文不进日志：{logs:?}"
    );
}

/// dsh 未初始化（`profiles/` 根目录不存在）：创建目标 profile 目录并照常投影。
///
/// dsh 之后初始化该 profile 时只补缺失的文件，已有的 `cordis.patch.yml`
/// 会被沿用，因此这里写下的条目不会白费。未装 dsh 的用户也不再看到一条
/// 恒定的「失败」。
#[test]
fn creates_the_profile_dir_when_the_dsh_home_is_not_initialized() {
    let window = crate::logging::capture::capture_window();
    // 不建 `~/.dsh/profiles/`：宿主的 config_dir 解析只会建出 `~/.dsh`。
    let home = tempfile::tempdir().unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    let files = project(home.path(), &providers, None).unwrap();

    assert_eq!(files.len(), 2, "投影成功并报告两个文件：{files:?}");
    assert!(patch_text(home.path()).contains("maestro-gateway:"));
    let logs = window.lines();
    assert!(
        logs.iter()
            .any(|line| line.contains("[plugin deepseek-harness log]")
                && line.contains("INFO")
                && line.contains("profiles/web")),
        "创建 profile 目录记一条 info 日志：{logs:?}"
    );
}

/// 未初始化时所有校验与渲染先做完、最后才建目录：校验失败不留下空目录，
/// 否则下一次投影会把「存在但没有 profile 的 profiles/」误判成已初始化。
#[test]
fn leaves_no_profile_dir_when_an_uninitialized_projection_fails() {
    // 不建 `~/.dsh/profiles/`。
    let home = tempfile::tempdir().unwrap();
    let mut hyphen = openai_provider("https://api.example.com/v1");
    hyphen.api_key = SecretText::Plaintext("sk-a".to_owned());
    let mut underscore = openai_provider("https://other.example.com/v1");
    underscore.api_key = SecretText::Plaintext("sk-b".to_owned());
    let providers = BTreeMap::from([
        provider("my-gateway", hyphen),
        provider("my_gateway", underscore),
    ]);

    let err = project(home.path(), &providers, None).unwrap_err();

    assert!(err.contains("maestro-my-gateway"), "{err}");
    assert!(
        !home.path().join(".dsh").join("profiles").exists(),
        "失败不留空目录"
    );
    assert!(
        !home.path().join(".dsh").join(".env").exists(),
        "失败不碰任何文件"
    );
}

/// patch 落盘失败时把 `.env` 回滚成旧内容：不留「新 .env + 旧 patch」的
/// 中间态（旧 patch 可能正引用刚被删掉的变量）。
#[cfg(unix)]
#[test]
fn rolls_back_the_env_file_when_the_patch_write_fails() {
    use std::os::unix::fs::PermissionsExt;

    let home = dsh_home();
    let profile_dir = patch_path(home.path()).parent().unwrap().to_path_buf();
    let old_env = "FOO=bar\nMAESTRO_GATEWAY='sk-old'\n";
    fs::write(env_path(home.path()), old_env).unwrap();

    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o500)).unwrap();
    // 以 root 跑测试时只读目录拦不住写入，回滚分支无法触发：还原后跳过。
    if fs::write(profile_dir.join(".probe"), b"").is_ok() {
        let _ = fs::remove_file(profile_dir.join(".probe"));
        fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);
    let err = project(home.path(), &providers, None).unwrap_err();

    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(err.contains("cordis.patch.yml"), "{err}");
    assert_eq!(env_text(home.path()), old_env, "patch 失败后 .env 回滚");
}

/// patch 落盘失败且 `.env` 原本不存在：回滚要把刚写出的 `.env` 删掉。
#[cfg(unix)]
#[test]
fn removes_the_env_file_when_the_patch_write_fails_and_env_did_not_exist() {
    use std::os::unix::fs::PermissionsExt;

    let home = dsh_home();
    let profile_dir = patch_path(home.path()).parent().unwrap().to_path_buf();
    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o500)).unwrap();
    // 以 root 跑测试时只读目录拦不住写入，回滚分支无法触发：还原后跳过。
    if fs::write(profile_dir.join(".probe"), b"").is_ok() {
        let _ = fs::remove_file(profile_dir.join(".probe"));
        fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);
    let err = project(home.path(), &providers, None).unwrap_err();

    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(err.contains("cordis.patch.yml"), "{err}");
    assert!(
        !env_path(home.path()).exists(),
        "原本没有 .env：回滚要删掉刚写出的文件"
    );
}

/// 引号值可以跨物理行：续行里出现 `MAESTRO_` 也只属于值本身，不能被当成
/// 受管声明删掉。反过来，受管声明自己的多行值要整条删干净。
#[test]
fn keeps_multiline_quoted_values_and_removes_managed_declarations_whole() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "FOO=\"first\nMAESTRO_FAKE=keep\nlast\"\nMAESTRO_OLD=\"a\nb\"\nUNQUOTED=foo \"bar\nMAESTRO_STALE='old'\nBAR=baz\n",
    )
    .unwrap();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk-new".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(
        env.contains("FOO=\"first\nMAESTRO_FAKE=keep\nlast\""),
        "无关声明的多行值原样保留：{env:?}"
    );
    assert!(!env.contains("MAESTRO_OLD"), "受管声明整条删除：{env:?}");
    assert!(
        !env.contains("MAESTRO_STALE"),
        "值中间的引号不开启跨行，后面的受管声明照常删除：{env:?}"
    );
    assert!(env.contains("BAR=baz"), "{env:?}");
    assert!(env.contains("MAESTRO_GATEWAY='sk-new'"), "{env:?}");
}

/// 受管行的引号到文件末尾都没闭合：Node 只把这一物理行当作值，后续行仍是
/// 独立声明。插件只能删掉这条受管行，不能把文件剩余内容当成它的值一起删掉。
#[test]
fn keeps_the_user_lines_after_an_unterminated_managed_quote() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "MAESTRO_OLD=\"unterminated\nFOO=bar\nBAZ=qux\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(!env.contains("MAESTRO_OLD"), "受管行删除：{env:?}");
    assert!(env.contains("FOO=bar"), "后续用户行保留：{env:?}");
    assert!(env.contains("BAZ=qux"), "后续用户行保留：{env:?}");
}

/// 受管值以 `\"` 结尾：Node 找的是「第一个同样的引号」，反斜杠不转义它，
/// 声明只占这一行。
#[test]
fn keeps_the_user_lines_after_a_managed_value_ending_with_a_backslash_quote() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "MAESTRO_OLD=\"a\\\"\nFOO=bar\nBAZ=qux\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(!env.contains("MAESTRO_OLD"), "受管行删除：{env:?}");
    assert!(env.contains("FOO=bar"), "后续用户行保留：{env:?}");
    assert!(env.contains("BAZ=qux"), "后续用户行保留：{env:?}");
}

/// 无关声明的值以未闭合引号结尾时，后续的受管行仍要删掉：否则已删除 Provider
/// 的凭据会残留在别人的值里。
#[test]
fn removes_a_managed_declaration_after_an_unterminated_unmanaged_value() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "FOO=\"unterminated\nMAESTRO_OLD='old'\nBAR=baz\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(env.contains("FOO=\"unterminated"), "用户的值保留：{env:?}");
    assert!(!env.contains("MAESTRO_OLD"), "受管声明照常删除：{env:?}");
    assert!(env.contains("BAR=baz"), "{env:?}");
}

/// 没有赋值的裸 `MAESTRO_NOTE` 不是声明（Node 直接跳过这一行），不能删。
#[test]
fn keeps_bare_managed_prefix_lines_without_an_assignment() {
    let home = dsh_home();
    fs::write(
        env_path(home.path()),
        "MAESTRO_NOTE\nMAESTRO_OLD='old'\nFOO=bar\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(env.contains("MAESTRO_NOTE"), "裸行保留：{env:?}");
    assert!(!env.contains("MAESTRO_OLD"), "受管声明删除：{env:?}");
    assert!(env.contains("FOO=bar"), "{env:?}");
}

/// 其余行的行尾逐字保留：CRLF 不会被归一成 LF。
#[test]
fn keeps_the_line_endings_of_unmanaged_lines() {
    let home = dsh_home();
    fs::write(env_path(home.path()), "FOO=bar\r\nBAZ=qux\r\n").unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(env.contains("FOO=bar\r\n"), "{env:?}");
    assert!(env.contains("BAZ=qux\r\n"), "{env:?}");
}

/// API Key 含单引号时改用双引号：Node 的解析器会把它读回原值。
#[test]
fn quotes_a_key_containing_a_single_quote_with_double_quotes() {
    let home = dsh_home();
    let mut gateway = openai_provider("https://api.example.com/v1");
    gateway.api_key = SecretText::Plaintext("sk'abc".to_owned());
    let providers = BTreeMap::from([provider("gateway", gateway)]);

    project(home.path(), &providers, None).unwrap();

    let env = env_text(home.path());
    assert!(env.contains("MAESTRO_GATEWAY=\"sk'abc\""), "{env:?}");
}

/// 无法原样表示的 API Key 整体失败，两个文件都不碰。
#[test]
fn fails_without_writing_when_the_api_key_cannot_be_represented() {
    for key in ["a'\"b", "a'\\b", "a\nb"] {
        let home = dsh_home();
        fs::write(env_path(home.path()), "OLD=1\n").unwrap();
        let mut gateway = openai_provider("https://api.example.com/v1");
        gateway.api_key = SecretText::Plaintext(key.to_owned());
        let providers = BTreeMap::from([provider("gateway", gateway)]);

        let err = project(home.path(), &providers, None).unwrap_err();

        assert!(err.contains(".env"), "{key:?}: {err}");
        assert_eq!(env_text(home.path()), "OLD=1\n", "{key:?}: 失败不碰 .env");
        assert!(!patch_path(home.path()).exists(), "{key:?}: 失败不落 patch");
    }
}

/// 条目没有 `config` 时补一个，`providers` 段只有本次投影的条目。
#[test]
fn adds_config_and_providers_when_the_entry_has_neither() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("config:"), "{patch}");
    assert!(patch.contains("providers:"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// 条目有 `config` 却没有 `providers`：补 `providers`，保留其它 config 键。
#[test]
fn adds_providers_when_the_config_has_other_keys() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    retryPolicy:\n      mode: normal\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("retryPolicy:"), "{patch}");
    assert!(patch.contains("providers:"), "{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// 后一条同 id 条目只带 `disabled` 时，生效的 config 仍属于前一条：投影必须
/// 改前一条，否则新 config 会把用户 providers 与 `retryPolicy` 整段顶掉。
#[test]
fn edits_the_entry_that_owns_the_effective_config() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    retryPolicy:\n      mode: normal\n    providers:\n      openai:\n        apiKeyEnv: OPENAI_API_KEY\n- id: llm-pi-ai\n  disabled: false\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(
        patch.contains("retryPolicy:"),
        "用户 config 键保留：{patch}"
    );
    assert!(patch.contains("openai:"), "用户 provider 保留：{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
    assert_eq!(
        patch.matches("  config:").count(),
        1,
        "生效 config 只有一份：{patch}"
    );
}

/// `id` 带引号写与裸写等价：不能因此追加第二条 `llm-pi-ai` 条目，那会把用户
/// 同一份 config 里的其它键整段顶掉。
#[test]
fn edits_an_entry_whose_id_is_quoted() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: \"llm-pi-ai\"\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    retryPolicy:\n      mode: normal\n    providers:\n      openai:\n        apiKeyEnv: OPENAI_API_KEY\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert_eq!(
        patch.matches("  config:").count(),
        1,
        "不追加第二条条目：{patch}"
    );
    assert!(patch.contains("retryPolicy:"), "用户 config 保留：{patch}");
    assert!(patch.contains("openai:"), "用户 provider 保留：{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// `providers` 的受管键带引号写法时也要清理：前缀按解码后的值判断。
#[test]
fn removes_quoted_managed_route_keys() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers:\n      \"maestro-old\":\n        apiKeyEnv: MAESTRO_OLD\n      openai:\n        apiKeyEnv: OPENAI_API_KEY\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(
        !patch.contains("maestro-old"),
        "带引号的受管键删除：{patch}"
    );
    assert!(!patch.contains("MAESTRO_OLD"), "{patch}");
    assert!(patch.contains("openai:"), "用户的 provider 保留：{patch}");
    assert!(patch.contains("maestro-gateway:"), "{patch}");
}

/// 同 id 但 `name` 不符的条目会被 dsh warn 跳过，生效 config 仍属于前一条：
/// 投影改前一条，不写进被跳过的条目。
#[test]
fn ignores_same_id_entries_whose_name_does_not_match() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    retryPolicy:\n      mode: normal\n    providers:\n      openai:\n        apiKeyEnv: OPENAI_API_KEY\n- id: llm-pi-ai\n  name: 'some-other-plugin'\n  config:\n    providers:\n      other:\n        apiKeyEnv: OTHER_KEY\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    assert!(patch.contains("retryPolicy:"), "生效条目保留：{patch}");
    assert!(
        patch.contains("openai:"),
        "生效条目的 provider 保留：{patch}"
    );
    assert!(patch.contains("other:"), "被跳过的条目不动：{patch}");
    let gateway = patch.find("maestro-gateway:").unwrap();
    let skipped = patch.find("some-other-plugin").unwrap();
    assert!(gateway < skipped, "新条目写进 name 正确的生效条目：{patch}");
}

/// 没有任何条目带 config 时，把 config 补到最后一条同 id 条目上。
#[test]
fn adds_config_to_the_last_entry_when_none_owns_one() {
    let home = dsh_home();
    fs::write(
        patch_path(home.path()),
        "- id: llm-pi-ai\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n- id: llm-pi-ai\n  disabled: false\n",
    )
    .unwrap();
    let providers = BTreeMap::from([provider(
        "gateway",
        openai_provider("https://api.example.com/v1"),
    )]);

    project(home.path(), &providers, None).unwrap();

    let patch = patch_text(home.path());
    let last = patch.rsplit_once("- id: llm-pi-ai").unwrap().1;
    assert!(last.contains("config:"), "config 补在最后一条：{patch}");
    assert!(last.contains("maestro-gateway:"), "{patch}");
}
