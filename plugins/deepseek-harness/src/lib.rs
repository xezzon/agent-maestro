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

use maestro_plugin_sdk::{Guest, Provider, export, get_config, log, write_atomic};
use serde::Deserialize;

mod env;
mod patch;
mod plan;

/// 默认 profile：插件表单留空时用它。
const DEFAULT_PROFILE: &str = "web";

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
        // profile 目录必须已经存在：插件不创建它，免得在 ~/.dsh/profiles/ 下
        // 留下半成品目录（dsh 自己管 profile 的创建）。
        if !Path::new(&profile_dir).is_dir() {
            return Err(format!(
                "dsh profile「{profile}」不存在：{PROFILES_DIR}/ 下没有这个目录；\
                 可用的 profile：{}",
                available_profiles()
            ));
        }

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

        // 再按顺序落盘：先 .env，再 patch。.env 写失败即整体失败、不落 patch，
        // 免得 patch 里出现「引用了不存在变量」的中间态。
        write_atomic("", ENV_FILE, env_content.as_bytes())?;
        write_atomic(&profile_dir, PATCH_FILE, patch_content.as_bytes())?;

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
    if !is_valid_profile(&profile) {
        return Err(format!(
            "插件表单指定的 profile「{profile}」不是合法名字：\
             只允许字母、数字、`.`、`-`、`_`，且不能含 `..`"
        ));
    }
    Ok(profile)
}

/// profile 名是否合法：首字符是字母或数字，其余是字母、数字、`.`、`-`、`_`，
/// 且不含 `..`（路径穿越）。
fn is_valid_profile(name: &str) -> bool {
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
        .collect();
    names.sort();
    if names.is_empty() {
        return format!("（{PROFILES_DIR}/ 下没有 profile 目录）");
    }
    names.join("、")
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
