//! 内置 DeepSeek Harness 插件：把 Maestro 录入的 Provider 投影进 dsh 的
//! profile patch 与 harness home 的 `.env`。
//!
//! 投影合同（写哪些文件、字段怎么映射、端点怎么选、失败语义）见本目录的
//! README.md，决策见 ADR 0025。宿主把 manifest 声明的 config_dir（dsh 即
//! `$HOME/.dsh`）预开放为 "/"，插件只写其中的 `profiles/<profile>/` 与 `.env`。
//!
//! 两个目标文件：
//!
//! - `profiles/<profile>/cordis.patch.yml`——provider 条目写进 `llm-pi-ai`
//!   条目的 `config.providers` 段；
//! - `.env`——API Key 以 `MAESTRO_*` 变量落盘，条目用 `apiKeyEnv` 引用。

use std::fs;
use std::path::Path;

use maestro_plugin_sdk::{Guest, Level, Provider, export, get_config, log, write_atomic};
use serde::Deserialize;

mod env;
mod patch;
mod plan;

/// 默认 profile：插件表单留空时用它。
const DEFAULT_PROFILE: &str = "web";

/// dsh 的保留目录名：`profiles/node_modules` 是模块拦截层，不能当 profile。
const RESERVED_PROFILE: &str = "node_modules";

/// profile 目录（相对 config_dir）。
const PROFILES_DIR: &str = "profiles";

/// profile 下的 patch 文件名。
const PATCH_FILE: &str = "cordis.patch.yml";

/// harness home 下的 `.env`（dsh 用 `process.loadEnvFile` 读它）。
const ENV_FILE: &str = ".env";

struct DeepSeekHarnessPlugin;

impl Guest for DeepSeekHarnessPlugin {
    fn write_providers(providers: Vec<Provider>) -> Result<Vec<String>, String> {
        // 目标 profile：表单指定，缺省 `web`。
        let profile = read_profile()?;
        let profile_dir = format!("{PROFILES_DIR}/{profile}");
        // profile 目录缺失分两种情形：
        //
        // - `profiles/` 根目录都不存在：dsh 从未初始化过。先记下这一点，等所有
        //   校验与渲染都通过、即将写盘时才创建目标 profile 目录——`initProfile`
        //   只补缺的文件，不会覆盖已有的 `cordis.patch.yml`，投影因此会被沿用；
        //   没装 dsh 的用户也不会在每轮投影里看到一条恒定的「失败」。
        // - `profiles/` 存在但目标 profile 不存在：dsh 已初始化，多半是表单把名字
        //   写错了。报错并列出可用 profile，不替用户凭空造一个 profile。
        let not_initialized = match fs::metadata(PROFILES_DIR) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(format!("读取 {PROFILES_DIR}/ 失败\n原因：{e}")),
            Ok(metadata) if !metadata.is_dir() => {
                return Err(format!("{PROFILES_DIR}/ 不是目录"));
            }
            Ok(_) if !Path::new(&profile_dir).is_dir() => {
                return Err(format!(
                    "dsh profile「{profile}」不存在：{PROFILES_DIR}/ 下没有这个目录；\
                     可用的 profile：{}",
                    available_profiles()
                ));
            }
            Ok(_) => false,
        };

        // 计划：选端点、拼条目、派生凭据变量名。变量名撞车在这里判掉——
        // 它是整体性问题，一个文件都不该碰。
        let plan = plan::plan(&providers)?;
        for (level, message) in &plan.events {
            log(*level, message);
        }

        // 先读 patch 文件：非法 YAML 之类的问题要在写任何文件之前就失败。
        let patch_file = patch::PatchFile::open(&Path::new(&profile_dir).join(PATCH_FILE))?;

        // 两个目标文件的内容都先算好：渲染出问题也要「一个文件都不碰」
        // （README「失败语义」）。
        let existing = read_optional(Path::new(ENV_FILE))?;
        let env_content = env::render(existing.as_deref(), &plan.credentials)?;
        let patch_content = patch_file.render(&plan.entries)?;

        // 校验都过了才创建目录：先前的失败不该在 ~/.dsh/profiles/ 下留下空目录，
        // 那会让下一次投影从「未初始化」误判成「已初始化」。
        if not_initialized {
            fs::create_dir_all(&profile_dir).map_err(|e| {
                remove_created_dirs(&profile_dir);
                format!("创建 {profile_dir} 失败\n原因：{e}")
            })?;
        }

        // 再按顺序落盘：先 .env，再 patch。两个文件无法真原子化，取舍是：
        // - .env 写失败：整体失败，patch 一个字节都不碰；
        // - patch 写失败：把 .env 回滚成旧内容（原本不存在就删掉），不留下
        //   「新 .env + 旧 patch」的中间态；回滚本身也失败时把两段原因一起上报。
        if let Err(error) = write_atomic("", ENV_FILE, env_content.as_bytes()) {
            if not_initialized {
                remove_created_dirs(&profile_dir);
            }
            return Err(error);
        }
        if let Err(error) = write_atomic(&profile_dir, PATCH_FILE, patch_content.as_bytes()) {
            let restore = match &existing {
                Some(text) => write_atomic("", ENV_FILE, text.as_bytes()),
                None => fs::remove_file(ENV_FILE)
                    .map_err(|e| format!("删除 {ENV_FILE} 失败\n原因：{e}")),
            };
            if not_initialized {
                remove_created_dirs(&profile_dir);
            }
            return Err(match restore {
                Ok(()) => error,
                Err(rollback) => format!("{error}\n回滚 {ENV_FILE} 也失败：{rollback}"),
            });
        }

        // 日志在两次写盘成功之后才宣称「写了投影」。
        if not_initialized {
            log(
                Level::Info,
                &format!("dsh not initialized: created {profile_dir} and wrote the projection"),
            );
        }

        // 报告顺序即「主文件在前」：patch 是人会去翻、会贴出来的那份，
        // 界面「打开文件」打开的是第一个。
        Ok(vec![
            format!("{profile_dir}/{PATCH_FILE}"),
            ENV_FILE.to_owned(),
        ])
    }
}

/// 插件表单（ADR 0017 / 0018）：只有一个字段 `profile`。
#[derive(Debug, Deserialize)]
struct Form {
    #[serde(default)]
    profile: Option<String>,
}

/// 读出目标 profile 名。
///
/// 缺省、空串按 `web` 处理；名字不合法（路径分隔符、`..`、空白等）即失败——
/// profile 名要拼成目录名，宁可早失败也不写去别处。
fn read_profile() -> Result<String, String> {
    let Some(raw) = get_config() else {
        return Ok(DEFAULT_PROFILE.to_owned());
    };
    let form: Option<Form> = serde_json::from_str(&raw)
        .map_err(|e| format!("插件配置的 form 段不是合法 JSON\n原因：{e}"))?;
    let Some(profile) = form.and_then(|form| form.profile) else {
        return Ok(DEFAULT_PROFILE.to_owned());
    };
    if profile.is_empty() {
        return Ok(DEFAULT_PROFILE.to_owned());
    }
    if profile == RESERVED_PROFILE {
        return Err(format!(
            "插件表单指定的 profile「{profile}」是 dsh 的保留目录（模块拦截层），不能用作 profile"
        ));
    }
    if !is_valid_profile(&profile) {
        return Err(format!(
            "插件表单指定的 profile「{profile}」不是合法名字：\
             只允许字母、数字、`.`、`-`、`_`，且不能含 `..`"
        ));
    }
    Ok(profile)
}

/// profile 名是否合法：首字符是字母或数字，其余是字母、数字、`.`、`-`、`_`，
/// 不含 `..`（路径穿越），且不是 dsh 的保留目录名。
fn is_valid_profile(name: &str) -> bool {
    if name == RESERVED_PROFILE {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    if name.contains("..") {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// `profiles/` 下实际存在的 profile 目录名（错误信息用）。
fn available_profiles() -> String {
    let Ok(entries) = fs::read_dir(PROFILES_DIR) else {
        return format!("（{PROFILES_DIR}/ 目录不存在）");
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != RESERVED_PROFILE)
        .collect();
    names.sort();
    if names.is_empty() {
        return format!("（{PROFILES_DIR}/ 下没有 profile 目录）");
    }
    names.join("、")
}

/// 未初始化时本次创建的空目录（`profiles/<profile>/`，必要时还有 `profiles/`）：
/// 写盘失败就把空目录删掉，别让 `profiles/` 从「不存在」变成「存在但里面没有
/// profile」——下一次投影会因此误判成 dsh 已初始化。只删空目录，非空即保留。
fn remove_created_dirs(profile_dir: &str) {
    let _ = fs::remove_dir(profile_dir);
    let _ = fs::remove_dir(PROFILES_DIR);
}

/// 读一个可选文件：不存在即 `None`，其它错误如实报错。
fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("读取 {} 失败\n原因：{e}", path.display())),
    }
}

export!(DeepSeekHarnessPlugin);
