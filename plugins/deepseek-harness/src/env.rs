//! `.env` 的重建：只增删本插件管理的 `MAESTRO_*` 声明，其余内容原样保留。
//!
//! dsh 的 harness home 有一个 `.env`（`process.loadEnvFile` 读它），用户
//! 自己的变量、注释与行序都在里面。本插件只管 `MAESTRO_` 前缀的声明：每轮
//! 先删掉全部受管声明，再按当前 Provider 列表追加——已删除的 Provider
//! 因此不留残渣。
//!
//! 「声明」不等于「物理行」：dotenv 允许引号值跨多行，一条
//! `FOO="first\nMAESTRO_FAKE=keep\nlast"` 的续行看起来像受管声明，其实只是
//! `FOO` 值的一部分。按行过滤会删掉续行、永久改坏 `FOO`，故这里按声明切分，
//! 整条声明命中前缀才删。引号行为与 Node 的 `process.loadEnvFile` 解析器一致：
//! 单引号、双引号与反引号都能跨行，闭合引号是「值里第一个同样的引号」（不认
//! `\"` 转义）；引号到文件末尾仍未闭合时，该声明只占当前物理行，后续行照常
//! 解析。

use crate::plan::{ApiKeyVar, ENV_PREFIX};

/// 重建 `.env` 的内容。
///
/// `existing` 是文件当前内容（文件不存在时为 `None`）。返回值是完整的新内容。
pub(crate) fn render(existing: Option<&str>, vars: &[ApiKeyVar]) -> Result<String, String> {
    let mut out = String::new();
    if let Some(text) = existing {
        // `split_inclusive` 保留原始行尾（含 CRLF）：未受管的行逐字写回，
        // 不把用户文件的换行风格归一掉。
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut index = 0;
        while index < lines.len() {
            let end = declaration_end(&lines, index);
            if !is_managed_declaration(lines[index]) {
                for line in &lines[index..end] {
                    out.push_str(line);
                }
            }
            index = end;
        }
        // 追加受管变量前补一个换行作分隔；原文件末行本来就带换行时不做任何事。
        if !out.is_empty() && !out.ends_with('\n') {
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

/// 从 `start` 行开始的一条声明占用的物理行数（含跨行的引号值）。
///
/// 空行与注释行各自只占一行。只有**值的首个非空白字符**是引号时才算跨行值
/// （与 Node 的解析器一致：值中间的引号不开启跨行）；引号值一直读到第一个
/// 同样的引号——不认 `\` 转义，故 `"a\"` 的闭合引号就是反斜杠后面那个。
fn declaration_end(lines: &[&str], start: usize) -> usize {
    let trimmed = lines[start].trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return start + 1;
    }
    let Some((opening, rest)) = opening_quote(trimmed) else {
        return start + 1;
    };
    let mut index = start;
    let mut text = rest;
    loop {
        if text.contains(opening) {
            return index + 1;
        }
        // 引号一直到文件末尾都没闭合：Node 只把当前物理行当作值，后续行仍是
        // 独立声明。若把剩余内容整段当成一条声明，受管行会连带删掉用户的行。
        if index + 1 >= lines.len() {
            return start + 1;
        }
        index += 1;
        text = lines[index];
    }
}

/// 声明的值是否以引号开头；是则返回引号与其后的文本。
fn opening_quote(line: &str) -> Option<(char, &str)> {
    let (_, value) = line.split_once('=')?;
    let value = value.trim_start();
    let first = value.chars().next()?;
    matches!(first, '\'' | '"' | '`').then(|| (first, &value[first.len_utf8()..]))
}

/// 该声明是否由本插件管理。
///
/// 认两种写法：`MAESTRO_X=…` 与 `export MAESTRO_X=…`（Node 的 dotenv 两者
/// 都认）。必须有赋值：裸 `MAESTRO_NOTE` 不是声明（Node 直接跳过这一行），
/// 删掉它会改动用户内容。注释行与空行一律不算。
fn is_managed_declaration(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let declaration = match trimmed.strip_prefix("export") {
        Some(rest) if rest.starts_with(|c: char| c.is_whitespace()) => rest.trim_start(),
        _ => trimmed,
    };
    let Some((key, _)) = declaration.split_once('=') else {
        return false;
    };
    key.trim().starts_with(ENV_PREFIX)
}

/// 按 `.env` 规则给值加引号。
///
/// 单引号包裹是唯一能原样保住 `+ / = \ "` 等字符的写法：Node 的 dotenv 在
/// 单引号里不做任何转义。值里带单引号时改用双引号——但双引号里反斜杠后跟
/// `n` 会被解义成换行，故此时值里不能再有反斜杠，否则写出的值会被改写；
/// 引号也不能出现，因为闭合引号会提前结束该值。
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
