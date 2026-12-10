mod config;
#[cfg(test)]
mod deepseek;
mod logger;
mod provider;
mod bindings {
    wasmtime::component::bindgen!({
        path: "../crates/maestro-plugin-sdk/wit",
        world: "plugin-world",
    });
}

pub(crate) use provider::SkippedProvider;
use std::path::Path;
use wasmtime::{
    Engine, StoreLimits, StoreLimitsBuilder,
    component::{Component, HasSelf, Linker},
};
use wasmtime_wasi::{FsPerms, ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView, p2};

use crate::errors::PluginError;

use super::LoadedPlugin;

/// 单次插件调用的执行预算（fuel）：投影任务的量级远小于该值，
/// 死循环或超量计算的插件会被中断并走失败路径，不会卡死投影。
const FUEL_BUDGET: u64 = 1 << 30;

/// 资源限制（防止恶意 memory.grow / table.grow 风暴，CWE-770）：
/// - 线性内存 64 MiB：覆盖一份 JSON 投影产物的体量上限。
/// - 表元素 1024：覆盖组件模型对 funcref 的一般需求。
/// - 单个组件典型会派生 2~4 个内部 core instance（host + component + 内嵌模块），
///   留出 8 以容纳更深的嵌套同时仍对实例数封顶。
/// - 单个组件：内存数 1（典型配置）；再小会与现有合法组件冲突。
const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
const TABLE_ELEMENTS_LIMIT: usize = 1024;
const MEMORY_COUNT_LIMIT: usize = 1;
const INSTANCE_LIMIT: usize = 8;

/// 构建资源限制。
fn build_store_limits() -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(MEMORY_LIMIT)
        .table_elements(TABLE_ELEMENTS_LIMIT)
        .memories(MEMORY_COUNT_LIMIT)
        .instances(INSTANCE_LIMIT)
        .build()
}

/// WASI 宿主状态：唯一被授权的写入面是预开放的插件配置目录。
struct HostState {
    table: ResourceTable,
    ctx: WasiCtx,
    /// 资源限制：注册到 wasmtime Store，约束 wasm 线性内存、表、实例增长。
    limits: StoreLimits,
    /// 插件 id：应用日志行的归属标识（`log` import 无法从调用方推断）。
    plugin_id: String,
    /// 插件配置的 `form` 段原始 JSON 文本（ADR 0018）：实例化之前由宿主就位，
    /// 组件经 `get-config` import 读取；无 form 段则 none。
    form: Option<String>,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl HostState {
    /// 预开放指定配置目录为写入面，配套资源限制，并在实例化之前就位插件配置的
    /// `form` 段（ADR 0018：组件 init 即可经 `get-config` import 读取）；用于实投影阶段。
    fn new(tool_dir: &Path, plugin_id: String, form: Option<String>) -> Result<Self, PluginError> {
        let mut builder = WasiCtxBuilder::new();
        builder
            .preopened_dir(tool_dir, "/", FsPerms::ReadWrite)
            .map_err(|e| PluginError::OpenConfigDir {
                detail: e.to_string(),
            })?;
        Ok(Self {
            table: ResourceTable::new(),
            ctx: builder.build(),
            limits: build_store_limits(),
            plugin_id,
            form,
        })
    }
}

/// 宿主侧链接器：WASI 环境 + 本合同的 import。
///
/// `log` 恒定提供（见 ADR 0013）：组件不引用该 import 即不受影响；但 WIT 包
/// 版本升级后宿主只注册当前版本，按旧版合同编译的组件仍需重编译。
/// 校验期与实投影期共用同一份配置，避免两条路径的 import 集合漂移。
fn build_linker(engine: &Engine) -> Result<Linker<HostState>, PluginError> {
    let mut linker: Linker<HostState> = Linker::new(engine);
    p2::add_to_linker_sync(&mut linker).map_err(|e| PluginError::WasiInit {
        detail: e.to_string(),
    })?;
    bindings::PluginWorld::add_to_linker::<_, HasSelf<HostState>>(&mut linker, |state| state)
        .map_err(|e| PluginError::PluginImportInit {
            detail: e.to_string(),
        })?;
    Ok(linker)
}

/// 已实例化的插件：实例化验证与实际调用共用同一管线。
pub(crate) struct InstantiatedPlugin {
    store: wasmtime::Store<HostState>,
    world: bindings::PluginWorld,
}

/// 把 wasm 字节编译成可实例化的 [`Component`]。
///
/// 测试构建下按字节内容缓存编译结果：Test 步里大量用例反复实例化同一批内置
/// 插件，`Component::new` 是主要耗时（每个约 1~9 秒，取决于 Cranelift 的优化
/// 级别）。缓存只在测试构建中存在，且测试共享同一个 [`Engine`]（见
/// `plugin::build_engine`），编译结果才能安全地跨用例复用。生产构建里每个
/// [`LoadedPlugin`] 只实例化少数几次，不值得持有进程级缓存。
fn compile_component(engine: &Engine, wasm: &[u8]) -> Result<Component, PluginError> {
    #[cfg(test)]
    let compiled = component_cache::compile(engine, wasm);
    #[cfg(not(test))]
    let compiled = Component::new(engine, wasm);
    compiled.map_err(|e| PluginError::InvalidComponent {
        detail: e.to_string(),
    })
}

/// 测试专用的组件编译缓存：键是 wasm 字节本身（不哈希成 `u64`，免得碰撞后
/// 静默复用一个由不同字节编译出的组件）。生产构建不包含这段代码。
#[cfg(test)]
mod component_cache {
    use std::{
        collections::HashMap,
        sync::{Mutex, OnceLock},
    };

    use wasmtime::{Engine, component::Component};

    struct Cached {
        /// 编译出该组件的 Engine：`Component` 只能在同一个 Engine 的 Store 上
        /// 实例化，缓存因此只对共享测试 Engine 有效。
        engine: Engine,
        component: Component,
    }

    static CACHE: OnceLock<Mutex<HashMap<Vec<u8>, Cached>>> = OnceLock::new();
    /// 每份字节内容被实际编译的次数（缓存命中不增加），供测试断言复用生效。
    static COMPILES: OnceLock<Mutex<HashMap<Vec<u8>, usize>>> = OnceLock::new();

    fn cache() -> &'static Mutex<HashMap<Vec<u8>, Cached>> {
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn compiles() -> &'static Mutex<HashMap<Vec<u8>, usize>> {
        COMPILES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn compile(engine: &Engine, wasm: &[u8]) -> Result<Component, wasmtime::Error> {
        // 持锁编译：同一份组件即使被并发用例同时请求，也只编译一次。
        let mut cache = cache().lock().expect("组件编译缓存锁不应中毒");
        if let Some(cached) = cache.get(wasm)
            && Engine::same(&cached.engine, engine)
        {
            return Ok(cached.component.clone());
        }
        // 换了 Engine 就不复用：不同 Engine 的组件不能混用，重新编译并替换缓存。
        let component = Component::new(engine, wasm)?;
        cache.insert(
            wasm.to_vec(),
            Cached {
                engine: engine.clone(),
                component: component.clone(),
            },
        );
        drop(cache);

        *compiles()
            .lock()
            .expect("组件编译计数锁不应中毒")
            .entry(wasm.to_vec())
            .or_insert(0) += 1;
        Ok(component)
    }

    /// 该字节内容被实际编译的次数：0 表示未编译，命中缓存后保持不变。
    pub(super) fn compiles_for(wasm: &[u8]) -> usize {
        compiles()
            .lock()
            .expect("组件编译计数锁不应中毒")
            .get(wasm)
            .copied()
            .unwrap_or(0)
    }
}

impl LoadedPlugin {
    /// 完整实例化：用于实投影（write_providers）。会预开放真实配置目录、
    /// 注册资源限制（防止恶意 memory.grow / table.grow 风暴，CWE-770）。
    pub(crate) fn instantiate_component(
        &self,
        engine: &Engine,
        form: Option<String>,
    ) -> Result<InstantiatedPlugin, PluginError> {
        let component = compile_component(engine, &self.wasm)?;
        // 预开放的写入面是装载时解析出的宿主绝对路径（见 `DeclaredConfigDir::resolve`）。
        let mut store = wasmtime::Store::new(
            engine,
            HostState::new(&self.meta.config_dir, self.id().to_owned(), form)?,
        );
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(FUEL_BUDGET)
            .map_err(|e| PluginError::SetFuel {
                detail: e.to_string(),
            })?;
        let linker = build_linker(engine)?;
        let world =
            bindings::PluginWorld::instantiate(&mut store, &component, &linker).map_err(|e| {
                PluginError::IncompatibleInterface {
                    detail: e.to_string(),
                }
            })?;
        Ok(InstantiatedPlugin { store, world })
    }
}

/// 链接期校验：组件字节反序列化、导入/导出类型匹配，不触发组件 init、
/// 不预开放真实配置目录。这是安装期使用的入口（见 ADR 0006：fail-fast）。
///
/// 校验的对象是 **wasm 字节**，与「插件是否已装载」无关——故它不挂在已装载的
/// 插件上，而是个独立入口：装配方要在解析配置目录（会建目录）之前问一句
/// 「这份 wasm 是不是合法组件」，不必先建出目录来（见 ADR 0022）。
pub(super) fn validate_component(
    engine: &Engine,
    wasm: &[u8],
    id: &str,
) -> Result<(), PluginError> {
    let component = compile_component(engine, wasm)?;
    let linker = build_linker(engine)?;
    // 组件模型的 instantiate_pre 不接收 Store：返回 Pre<()> 表示类型检查通过，
    // 不触发组件 init、不调用 host 函数。这正是安装期校验所需的最小集合。
    linker
        .instantiate_pre(&component)
        .map_err(|e| PluginError::IncompatibleInterface {
            detail: e.to_string(),
        })?;
    log::debug!("plugin validated: id={id}");
    Ok(())
}

#[cfg(test)]
mod testutil {
    use std::path::PathBuf;

    use super::*;
    use crate::paths::Paths;
    use crate::plugin::{PlacedPlugin, testutil};

    /// 已装载的插件：走真实装载路径（`PlacedPlugin::load` 解析 `config_dir`）。
    /// manifest 声明的 `config_dir` 由调用方给（平台基准目录全部指向传入的
    /// 临时目录），解析结果随插件一并返回——断言对着它写，路径不必硬编码
    /// 两次。装载接收 [`Paths`] 值、不读进程级全局（#141 I-4）。
    ///
    /// id 与 config_dir 都可传：不同内置插件的写入面不同（pi 是 `$HOME/.pi`、
    /// DeepSeek Harness 是 `$HOME/.dsh`），断言要对着各自的目录写。
    pub(crate) fn loaded_plugin(
        root: &Path,
        id: &str,
        config_dir: &str,
        wasm: &[u8],
    ) -> (LoadedPlugin, PathBuf) {
        let paths = Paths::from_root(root);
        let manifest = testutil::manifest_json(id, config_dir, "plugin.wasm");
        let loaded = PlacedPlugin::new(&root.join("placed"), manifest, wasm)
            .load(&paths)
            .unwrap();
        let config_dir = loaded.meta.config_dir.clone();
        (loaded, config_dir)
    }

    /// 内置 pi 插件：写面恒为 `$HOME/.pi`。
    pub(crate) fn loaded_pi_plugin(root: &Path, wasm: &[u8]) -> (LoadedPlugin, PathBuf) {
        loaded_plugin(root, "pi", "$HOME/.pi", wasm)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{compile_component, testutil::loaded_pi_plugin, validate_component};
    use crate::plugin::{build_engine, builtin};

    /// 测试构建的编译缓存按 wasm 字节复用：同一份组件只编译一次。
    /// 用一段唯一的空组件 WAT 文本，避免与其它用例共享缓存键。
    #[test]
    fn compile_component_reuses_the_cached_component_for_the_same_bytes() {
        let wasm = b"(component (core module))";

        compile_component(&build_engine(), wasm).unwrap();
        compile_component(&build_engine(), wasm).unwrap();

        assert_eq!(super::component_cache::compiles_for(wasm), 1);
    }

    #[test]
    fn instantiate_rejects_bytes_that_are_not_a_component() {
        let root = tempfile::tempdir().unwrap();

        let (plugin, _) = loaded_pi_plugin(root.path(), b"not a wasm component");
        let Err(err) = plugin.instantiate_component(&build_engine(), None) else {
            panic!("非组件字节不应通过实例化校验");
        };

        assert!(err.contains("不是有效的 WASM 组件"), "{err}");
    }

    #[test]
    fn validate_rejects_bytes_that_are_not_a_component() {
        let root = tempfile::tempdir().unwrap();

        let (plugin, _) = loaded_pi_plugin(root.path(), b"not a wasm component");
        let Err(err) = validate_component(&build_engine(), &plugin.wasm, "pi") else {
            panic!("非组件字节不应通过 validate");
        };

        assert!(err.contains("不是有效的 WASM 组件"), "{err}");
    }

    #[test]
    fn validate_accepts_a_valid_component() {
        let root = tempfile::tempdir().unwrap();

        let (plugin, _) = loaded_pi_plugin(root.path(), builtin::PI_WASM);
        validate_component(&build_engine(), &plugin.wasm, "pi").expect("内置 pi 应通过 validate");
    }

    /// 关键安全约束：链接期校验不触发组件 init、不预开放真实配置目录。
    /// 若实现回退到完整实例化，下面的标记文件会被 init 代码读写。
    #[test]
    fn validate_does_not_touch_the_real_config_dir() {
        let root = tempfile::tempdir().unwrap();
        // 标记文件落在装载解析出的 config_dir 内：正是投影时预开放为组件 `/` 的目录。
        let (plugin, config_dir) = loaded_pi_plugin(root.path(), builtin::PI_WASM);
        let marker = config_dir.join("marker.txt");
        let original = "original-content";
        fs::write(&marker, original).unwrap();

        validate_component(&build_engine(), &plugin.wasm, "pi").expect("validate 应通过");

        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            original,
            "validate 不得触碰真实配置目录"
        );
    }

    /// form 在实例化之前就位 HostState（ADR 0018）：组件 init 即可经 `get-config`
    /// import 读取，递送语义由 `execution::config` 的宿主实现单测钉住。
    #[test]
    fn instantiate_component_places_the_form_into_host_state_before_instantiation() {
        let root = tempfile::tempdir().unwrap();
        let (plugin, _) = loaded_pi_plugin(root.path(), builtin::PI_WASM);

        let instantiated = plugin
            .instantiate_component(&build_engine(), Some(r#"{"model":"kimi"}"#.to_owned()))
            .unwrap();

        assert_eq!(
            instantiated.store.data().form.as_deref(),
            Some(r#"{"model":"kimi"}"#),
            "form 应在实例化前写入宿主状态"
        );
    }

    #[test]
    fn wasm_call_is_interrupted_when_fuel_exhausted() {
        let root = tempfile::tempdir().unwrap();
        let (plugin, _) = loaded_pi_plugin(root.path(), builtin::PI_WASM);
        let mut plugin = plugin.instantiate_component(&build_engine(), None).unwrap();

        // 预算归零：第一条 guest 指令即触发 fuel 耗尽中断，调用转错误路径。
        plugin.store.set_fuel(0).unwrap();
        let handle = plugin.world.maestro_plugin_plugin();
        let err = handle
            .call_write_providers(&mut plugin.store, &[])
            .expect_err("fuel 耗尽应中断 wasm 调用");
        assert!(format!("{err:#}").contains("fuel"), "实际错误：{err:#}");
    }
}
