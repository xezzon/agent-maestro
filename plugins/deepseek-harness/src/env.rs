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
//! 整条声明命中前缀才删。引号与 Node 的解析器一致：单引号、双引号与反引号都
//! 能跨行，只有双引号里的 `\` 转义下一个字符。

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
/// （与 Node 的解析器一致：值中间的引号不开启跨行）；引号值一直读到配对的
/// 引号，中途的 `MAESTRO_` 行属于值本身，不是声明。
fn declaration_end(lines: &[&str], start: usize) -> usize {
    let trimmed = lines[start].trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return start + 1;
    }
    let Some((opening, rest)) = opening_quote(trimmed) else {
        return start + 1;
    };
    let mut quote = Some(opening);
    let mut escaped = false;
    let mut index = start;
    let mut text = rest;
    loop {
        for ch in text.chars() {
            match quote {
                Some('"') if escaped => escaped = false,
                Some('"') if ch == '\\' => escaped = true,
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None => break,
            }
        }
        if quote.is_none() || index + 1 >= lines.len() {
            return index + 1;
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
/// 都认）。注释行与空行一律不算。
fn is_managed_declaration(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let declaration = match trimmed.strip_prefix("export") {
        Some(rest) if rest.starts_with(|c: char| c.is_whitespace()) => rest.trim_start(),
        _ => trimmed,
    };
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
