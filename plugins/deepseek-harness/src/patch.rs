//! `cordis.patch.yml` 的编辑：格式保真地维护 `llm-pi-ai` 条目的 `providers` 段。
//!
//! dsh 的 patch 层是一个**顶层 YAML 数组**，数组元素是 loader 的 patch 条目
//! （按 id 定位的 config 覆盖、禁用开关与 insert 列表）。本插件只维护其中
//! `id: llm-pi-ai` 那一条的 `config.providers`：
//!
//! - 该条目不存在时插入完整条目（`id` + `name` + `config`）；
//! - 存在时只改它的 `config.providers`：先删掉全部 `maestro-` 前缀的键，
//!   再写入当前 Provider 列表。
//!
//! 其余一切原样保留：别的 patch 条目、同一条目里 `providers` 之外的 config
//! 键、文件注释与缩进、用户自己手写的 provider。做法是**无损编辑**（yaml-edit
//! 的语法树），不是「全量解析后重新序列化」。

use std::path::Path;
use std::str::FromStr;

use yaml_edit::{Mapping, MappingBuilder, Sequence, YamlBuilder, YamlFile};

use crate::plan::{ProviderEntry, ROUTE_PREFIX};

/// dsh 里 `llm-pi-ai` 插件的 id：patch 条目按它定位。
pub(crate) const PLUGIN_ID: &str = "llm-pi-ai";

/// dsh 里 `llm-pi-ai` 插件的包名：写进条目的 `name`，dsh 按 id 定位后核对
/// `name`，不符即 warn 跳过（README「条目」）。
pub(crate) const PLUGIN_NAME: &str = "@deepseek-ai/dsh-llm-pi-ai";

/// 已读入并校验过的 patch 文件。
pub(crate) struct PatchFile {
    /// 解析后的文件（无损语法树）。
    file: YamlFile,
    /// 源文本：顶层条目缺失且序列为空时，用它做一次字节范围替换。
    source: String,
}

impl PatchFile {
    /// 读入并校验 patch 文件。
    ///
    /// 文件不存在不是错误：本次投影会把它建出来。文件存在但不是合法 YAML、
    /// 顶层不是数组、`llm-pi-ai` 条目的结构不符预期，即整体失败（不碰任何
    /// 文件）——校验在这里做完，写 `.env` 之前就已知道这次投影会不会失败。
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let source = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("读取 {} 失败\n原因：{e}", path.display())),
        };
        let file = YamlFile::from_str(&source)
            .map_err(|e| format!("{} 不是合法 YAML\n原因：{e}", path.display()))?;
        let patch = PatchFile { file, source };
        // 顶层必须是数组（dsh 的 patch 层形状）：不是就整体失败，不重建文件。
        if let Some(document) = patch.file.document()
            && document.as_sequence().is_none()
        {
            return Err(format!(
                "{} 的顶层不是 YAML 数组，dsh 的 patch 层应当是数组",
                path.display()
            ));
        }
        if let Some(entry) = patch.target_entry()? {
            check_entry_shape(&entry)?;
        }
        Ok(patch)
    }

    /// 生效的 `llm-pi-ai` 条目（顶层数组里的元素）。
    ///
    /// dsh 的 patch 逐条应用，且只替换**这一条出现过的顶层键**：后一条只带
    /// `disabled` 时，前一条的 `config` 仍然生效。因此生效的 config 属于
    /// **最后一个带 `config` 键的同 id 条目**；没有任何条目带 config 时，才落到
    /// 最后一条同 id 条目上（向它补一个 config，不会顶掉谁）。
    fn target_entry(&self) -> Result<Option<Mapping>, String> {
        let Some(document) = self.file.document() else {
            return Ok(None);
        };
        let sequence = document
            .as_sequence()
            .ok_or_else(|| "cordis.patch.yml 的顶层不是 YAML 数组".to_owned())?;
        let Some(index) = effective_entry(&sequence) else {
            return Ok(None);
        };
        let node = sequence
            .get(index)
            .ok_or_else(|| "cordis.patch.yml 的 llm-pi-ai 条目不见了".to_owned())?;
        // 这里的 clone 与 `edit_entry` 里的几处 clone 是刻意依赖：yaml-edit 的
        // 语法树节点可以从 `&self` 修改，克隆共享同一棵树，改副本即改原文。
        // 不要把它们当成多余克隆删掉，否则投影会静默丢失。
        let entry = node
            .as_mapping()
            .cloned()
            .ok_or_else(|| "cordis.patch.yml 的 llm-pi-ai 条目不是映射".to_owned())?;
        Ok(Some(entry))
    }

    /// 应用投影计划，返回新的文件内容。
    ///
    /// `entries` 是要写进 `config.providers` 的条目（已按 Provider 顺序排好）。
    pub(crate) fn render(&self, entries: &[ProviderEntry]) -> Result<String, String> {
        let Some(document) = self.file.document() else {
            // 空文件或只有注释（还没有任何条目）：保留原文，在它后面追加条目。
            let mut text = self.source.clone();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&entry_text(entries));
            return Ok(text);
        };
        let sequence = document
            .as_sequence()
            .ok_or_else(|| "cordis.patch.yml 的顶层不是 YAML 数组".to_owned())?;

        match self.target_entry()? {
            Some(entry) => {
                edit_entry(&entry, entries)?;
                Ok(self.file.to_string())
            }
            None => {
                if sequence.is_empty() {
                    // 空序列（dsh 模板写的是 `[]`）：整份序列换成一个条目。
                    // 序列之外的内容（文件头的注释）逐字保留。
                    let range = sequence.byte_range();
                    let start = (range.start as usize).min(self.source.len());
                    let end = (range.end as usize).min(self.source.len());
                    let mut text = String::with_capacity(self.source.len() + 64);
                    text.push_str(&self.source[..start]);
                    text.push_str(&entry_text(entries));
                    text.push_str(&self.source[end..]);
                    Ok(text)
                } else {
                    // 已有别的 patch 条目：追加一条，缩进由 yaml-edit 负责。
                    sequence.push(entry_mapping(entries));
                    Ok(self.file.to_string())
                }
            }
        }
    }
}

/// 生效的 `llm-pi-ai` 条目在顶层数组里的下标。
///
/// 取**最后一个带 `config` 键**的同 id 条目：后一条不带 config 时前一条的
/// config 仍然生效，往后面那条写 config 会把前一条整段顶掉。没有条目带
/// config 时退回最后一条同 id 条目。
///
/// `id` 与 `name` 都按解码后的值比较：带引号写法的 `"llm-pi-ai"` 与裸写等价。
/// `name` 存在但不等于本插件包名的条目会被 dsh warn 跳过，不算生效条目。
fn effective_entry(sequence: &Sequence) -> Option<usize> {
    let mut last = None;
    let mut last_with_config = None;
    for (index, node) in sequence.values().enumerate() {
        let Some(mapping) = node.as_mapping() else {
            continue;
        };
        let id = mapping
            .get("id")
            .and_then(|id| id.as_scalar().map(|scalar| scalar.as_string()));
        if id.as_deref() != Some(PLUGIN_ID) {
            continue;
        }
        let name = mapping
            .get("name")
            .and_then(|name| name.as_scalar().map(|scalar| scalar.as_string()));
        if name.is_some_and(|name| name != PLUGIN_NAME) {
            continue;
        }
        last = Some(index);
        if mapping.get("config").is_some() {
            last_with_config = Some(index);
        }
    }
    last_with_config.or(last)
}

/// 校验 `llm-pi-ai` 条目的结构：`config` 与 `config.providers` 存在时必须是
/// 映射。结构不符预期即失败，不重建文件——不静默改写用户写坏的内容。
fn check_entry_shape(entry: &Mapping) -> Result<(), String> {
    if let Some(config) = entry.get("config")
        && config.as_mapping().is_none()
    {
        return Err("cordis.patch.yml 的 llm-pi-ai 条目里 config 不是映射".to_owned());
    }
    if let Some(config) = entry.get("config")
        && let Some(providers) = config.as_mapping().and_then(|c| c.get("providers"))
        && providers.as_mapping().is_none()
    {
        return Err("cordis.patch.yml 的 llm-pi-ai 条目里 config.providers 不是映射".to_owned());
    }
    Ok(())
}

/// 改一条已存在的 `llm-pi-ai` 条目：只动它的 `config.providers`。
fn edit_entry(entry: &Mapping, entries: &[ProviderEntry]) -> Result<(), String> {
    let config = match entry.get("config") {
        None => {
            // 条目还没有 config：建一个（providers 是它唯一的键）。
            entry.set(
                "config",
                into_mapping(config_fields(MappingBuilder::new(), entries)),
            );
            return Ok(());
        }
        Some(node) => {
            // 同 `target_entry`：clone 共享语法树，改副本即改原文，是刻意依赖。
            node.as_mapping()
                .cloned()
                .ok_or_else(|| "cordis.patch.yml 的 llm-pi-ai 条目里 config 不是映射".to_owned())?
        }
    };

    match config.get("providers") {
        None => {
            config.set(
                "providers",
                into_mapping(providers_fields(MappingBuilder::new(), entries)),
            );
            Ok(())
        }
        Some(node) => {
            // 同 `target_entry`：clone 共享语法树，改副本即改原文，是刻意依赖。
            let providers = node.as_mapping().cloned().ok_or_else(|| {
                "cordis.patch.yml 的 llm-pi-ai 条目里 config.providers 不是映射".to_owned()
            })?;
            // 先清掉本插件写的条目：已删除的 Provider 因此不留残渣。
            let managed: Vec<_> = providers
                .keys()
                .filter(|key| {
                    key.as_scalar()
                        .is_some_and(|scalar| scalar.as_string().starts_with(ROUTE_PREFIX))
                })
                .collect();
            for key in managed {
                providers.remove(key);
            }
            // 清掉后只剩本插件的内容（没有用户手写的条目）：整段按块式重建。
            // `providers` 是 flow 写法时（例如历史遗留的空 `{}`），原位 set 会把
            // 新条目写成内联 JSON 风格；这一段完全归本插件所有，重建不影响用户
            // 内容，也把可读的块式 YAML 还回来。用户条目还在时就原位更新，保留
            // 他们原有的写法。
            if providers.is_empty() {
                config.set(
                    "providers",
                    into_mapping(providers_fields(MappingBuilder::new(), entries)),
                );
                return Ok(());
            }
            for provider in entries {
                providers.set(
                    provider.route.as_str(),
                    into_mapping(provider_fields(MappingBuilder::new(), provider)),
                );
            }
            Ok(())
        }
    }
}

/// `config` 段（`providers` 是它唯一的键），续写在给定 builder 上。
fn config_fields(builder: MappingBuilder, entries: &[ProviderEntry]) -> MappingBuilder {
    builder.mapping("providers", |providers| {
        providers_fields(providers, entries)
    })
}

/// `providers` 段：键是 route id，值是 provider 条目。
fn providers_fields(mut builder: MappingBuilder, entries: &[ProviderEntry]) -> MappingBuilder {
    for provider in entries {
        builder = builder.mapping(provider.route.as_str(), |fields| {
            provider_fields(fields, provider)
        });
    }
    builder
}

/// 把 builder 收成一个 mapping：`build_document()` 的根必然映射，这层收拢只是
/// 取值的固定动作。
fn into_mapping(builder: MappingBuilder) -> Mapping {
    builder.build_document().as_mapping().expect("mapping")
}

/// 一条 provider 的字段（不含 route 键）。
fn provider_fields(builder: MappingBuilder, provider: &ProviderEntry) -> MappingBuilder {
    let mut builder = builder.pair("displayName", provider.display_name.as_str());
    builder = builder.pair("api", provider.api);
    builder = builder.pair("baseURL", provider.base_url.as_str());
    if let Some(env) = &provider.api_key_env {
        builder = builder.pair("apiKeyEnv", env.as_str());
    }
    if !provider.headers.is_empty() {
        builder = builder.mapping("headers", |mut headers| {
            for (name, value) in &provider.headers {
                headers = headers.pair(name.as_str(), value.as_str());
            }
            headers
        });
    }
    builder.sequence("models", |mut models| {
        for model in &provider.models {
            models = models.item(into_mapping(model_fields(MappingBuilder::new(), model)));
        }
        models
    })
}

/// 一条模型的字段（不含 `id` 之外的东西：显示名与两项上限）。
fn model_fields(builder: MappingBuilder, model: &crate::plan::ModelFields) -> MappingBuilder {
    let mut builder = builder.pair("id", model.id.as_str());
    if let Some(name) = &model.name {
        builder = builder.pair("name", name.as_str());
    }
    if let Some(window) = model.context_window {
        builder = builder.pair("contextWindow", window);
    }
    if let Some(tokens) = model.max_tokens {
        builder = builder.pair("maxTokens", tokens);
    }
    builder
}

/// 完整的 `llm-pi-ai` 条目（`id` + `name` + `config`）。
fn entry_mapping(entries: &[ProviderEntry]) -> Mapping {
    into_mapping(
        MappingBuilder::new()
            .pair("id", PLUGIN_ID)
            .pair("name", PLUGIN_NAME)
            .mapping("config", |config| config_fields(config, entries)),
    )
}

/// 完整的 `llm-pi-ai` 条目渲染成的 YAML 文本（顶层数组的一个元素）。
fn entry_text(entries: &[ProviderEntry]) -> String {
    YamlBuilder::sequence()
        .item(entry_mapping(entries))
        .build_document()
        .to_string()
}
