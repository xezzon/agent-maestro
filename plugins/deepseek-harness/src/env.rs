//! `.env` 的行级重建：只增删本插件管理的 `MAESTRO_*` 变量，其余行原样保留。
//!
//! dsh 的 harness home 有一个 `.env`（`process.loadEnvFile` 读它），用户
//! 自己的变量、注释与行序都在里面。本插件只管 `MAESTRO_` 前缀的行：每轮
//! 先删掉全部 `MAESTRO_` 行，再按当前 Provider 列表追加——已删除的 Provider
//! 因此不留残渣。

use crate::plan::{ApiKeyVar, ENV_PREFIX};

/// 重建 `.env` 的内容。
///
/// `existing` 是文件当前内容（文件不存在时为 `None`）。返回值是完整的新内容。
pub(crate) fn render(existing: Option<&str>, vars: &[ApiKeyVar]) -> Result<String, String> {
    let mut out = String::new();
    if let Some(text) = existing {
        for line in text.lines() {
            if is_managed(line) {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    for var in vars {
        out.push_str(&var.name);
        out.push('=');
        out.push_str(&quote(&var.value)?);
        out.push('\n');
    }
    Ok(out)
}

/// 该行是否声明了本插件管理的变量。
///
/// 认两种写法：`MAESTRO_X=…` 与 `export MAESTRO_X=…`（Node 的 dotenv 两者
/// 都认）。注释行与空行一律不算。
fn is_managed(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let declaration = trimmed
        .strip_prefix("export ")
        .unwrap_or(trimmed)
        .trim_start();
    declaration.starts_with(ENV_PREFIX)
}

/// 按 `.env` 规则给值加引号。
///
/// 单引号包裹是唯一能原样保住 `+ / = \ "` 等字符的写法：Node 的 dotenv 在
/// 单引号里不做任何转义。值里带单引号时改用双引号——但双引号里 `\n` 与
/// `\r` 会被解义，故此时值里不能再有反斜杠与引号，否则报错而不是写出一个
/// 会被改写的值。
fn quote(value: &str) -> Result<String, String> {
    if value.contains('\n') || value.contains('\r') {
        return Err("API Key 含换行，无法写进 .env".to_owned());
    }
    if !value.contains('\'') {
        return Ok(format!("'{value}'"));
    }
    if value.contains('"') || value.contains('\\') {
        return Err(
            "API Key 含单引号且含双引号或反斜杠，.env 无法原样表示；请换一枚 API Key".to_owned(),
        );
    }
    Ok(format!("\"{value}\""))
}
