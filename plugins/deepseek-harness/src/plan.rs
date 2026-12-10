//! 投影计划：把一批 Provider 推导成 dsh 侧要写的条目与凭据变量。
//!
//! 计划是纯计算：读 Provider、选端点、拼条目、派生凭据变量名，**不碰文件**。
//! 写盘在 [`crate::patch`] 与 [`crate::env`]；日志事件在这里攒好，交给
//! [`crate`] 经插件的 `logger` import 上报（消息里绝不带凭证）。

use std::collections::BTreeMap;

use maestro_plugin_sdk::{Level, Model, Protocol, Provider};

/// dsh 的 route id 前缀：归属标记。插件只删带此前缀的键，用户手写的
/// provider 一律不动（README「合并与清理」）。
pub(crate) const ROUTE_PREFIX: &str = "maestro-";

/// 凭据变量名前缀：`.env` 里由本插件管理的变量一律以此开头。
pub(crate) const ENV_PREFIX: &str = "MAESTRO_";

/// 一条模型在 dsh 侧的字段（`providers.<route>.models[]`）。
pub(crate) struct ModelFields {
    pub(crate) id: String,
    /// 显示名：Maestro 里为空则不写 `name`。
    pub(crate) name: Option<String>,
    /// 上下文窗口：未设置则不写，交给 dsh 的默认值。
    pub(crate) context_window: Option<u32>,
    /// 单次最大输出：未设置则不写。
    pub(crate) max_tokens: Option<u32>,
}

/// 一条 provider 条目（`providers.<route>`）。
pub(crate) struct ProviderEntry {
    /// route id：`maestro-<slug>`。
    pub(crate) route: String,
    /// 展示名：裸 slug（模型选择器里显示用户熟悉的名字）。
    pub(crate) display_name: String,
    /// 线协议：`openai-completions` 或 `anthropic-messages`。
    pub(crate) api: &'static str,
    /// 端点：所选端点的原样值。
    pub(crate) base_url: String,
    /// 凭据变量名：API Key 为空时为 `None`（不写 `apiKeyEnv`）。
    pub(crate) api_key_env: Option<String>,
    /// 自定义 HTTP header（名 → 值）；为空则整段省略。
    pub(crate) headers: Vec<(String, String)>,
    /// 模型列表。
    pub(crate) models: Vec<ModelFields>,
}

/// 一条 API Key 变量（`.env` 里的一行）。
pub(crate) struct ApiKeyVar {
    /// 变量名：`MAESTRO_<SLUG>`。
    pub(crate) name: String,
    /// 值：API Key 真值。
    pub(crate) value: String,
}

/// 投影计划：条目 + 凭据 + 日志事件。
pub(crate) struct Plan {
    /// 要写进 `config.providers` 的条目（按 Provider 顺序）。
    pub(crate) entries: Vec<ProviderEntry>,
    /// 要写进 `.env` 的 API Key 变量（按 Provider 顺序）。
    pub(crate) credentials: Vec<ApiKeyVar>,
    /// 投影期间的非致命事件：交给插件的 `logger` 上报。
    pub(crate) events: Vec<(Level, String)>,
}

/// 算出投影计划。
///
/// 端点选择沿用既有通则（ADR 0016）：界面所选协议确有端点则用它；否则只剩
/// 一个端点则用它；否则多端点且无有效选择时优先 `openai-completions`。
///
/// 逐条跳过的问题（模型列表为空）只记一条 warning，其余 Provider 照常投影；
/// 整体性的问题（凭据变量名撞车）直接失败，不碰任何文件。
pub(crate) fn plan(providers: &[Provider]) -> Result<Plan, String> {
    let mut entries = Vec::new();
    let mut credentials = Vec::new();
    let mut events = Vec::new();
    // route id → slug：两条 slug 派生到同一个 route id 即整体失败。
    let mut route_owners: BTreeMap<String, String> = BTreeMap::new();

    for provider in providers {
        let Some(index) = select_endpoint(provider) else {
            // 零端点的 Provider 由宿主在映射层跳过（ADR 0016），这里是防御分支。
            events.push((
                Level::Warning,
                format!(
                    "Provider \"{}\" has no usable endpoint; skipping",
                    provider.slug
                ),
            ));
            continue;
        };
        let selected = &provider.endpoints[index];
        if provider.endpoints.len() > 1 {
            let discarded = provider
                .endpoints
                .iter()
                .enumerate()
                .find(|(other, _)| *other != index)
                .map(|(_, endpoint)| endpoint);
            if let Some(discarded) = discarded {
                events.push((
                    Level::Info,
                    format!(
                        "Provider \"{}\" is projected on the {} endpoint; the {} endpoint is not projected",
                        provider.slug,
                        protocol_name(selected.protocol),
                        protocol_name(discarded.protocol),
                    ),
                ));
            }
        }
        if provider.models.is_empty() {
            events.push((
                Level::Warning,
                format!(
                    "Provider \"{}\" has no models; skipping it (dsh serves no model for a route without one)",
                    provider.slug
                ),
            ));
            continue;
        }

        let route = route_id(&provider.slug);
        let env_name = api_key_var(&provider.slug);
        if let Some(other) = route_owners.get(&route) {
            // route id 与 API Key 变量名都由 slug 派生且一一对应，故这条检查
            // 同时挡住两处撞名。
            return Err(format!(
                "Provider「{}」与「{other}」派生到同一个 dsh route id「{route}」\
                 （API Key 变量名「{env_name}」也相同）；请改掉其中一个 Provider 的 slug",
                provider.slug
            ));
        }
        route_owners.insert(route.clone(), provider.slug.clone());

        let api_key = provider.api_key.as_deref().filter(|key| !key.is_empty());
        if let Some(key) = api_key {
            credentials.push(ApiKeyVar {
                name: env_name.clone(),
                value: key.to_owned(),
            });
        }

        entries.push(ProviderEntry {
            route,
            display_name: provider.slug.clone(),
            api: protocol_name(selected.protocol),
            base_url: selected.base_url.clone(),
            api_key_env: api_key.map(|_| env_name),
            headers: provider
                .custom_header
                .iter()
                .map(|header| (header.name.clone(), header.value.clone()))
                .collect(),
            models: provider.models.iter().map(model_fields).collect(),
        });
    }

    Ok(Plan {
        entries,
        credentials,
        events,
    })
}

/// 选择投影端点（ADR 0016 的兜底链），返回它在端点列表里的下标。
fn select_endpoint(provider: &Provider) -> Option<usize> {
    if let Some(selected) = &provider.selected_protocol
        && let Some(index) = provider
            .endpoints
            .iter()
            .position(|endpoint| &endpoint.protocol == selected)
    {
        return Some(index);
    }
    if provider.endpoints.len() == 1 {
        return Some(0);
    }
    // 零端点：宿主在映射层就跳过（ADR 0016），这里按防御分支返回 None。
    if provider.endpoints.is_empty() {
        return None;
    }
    provider
        .endpoints
        .iter()
        .position(|endpoint| matches!(endpoint.protocol, Protocol::OpenaiCompletions))
        .or(Some(0))
}

/// dsh 的 route id：`maestro-<slug>`，slug 里的 `_` 写作 `-`。
///
/// dsh 的 route id 只允许 `[a-z][a-z0-9-]*`，而 Maestro 的 slug 还允许 `_`：
/// route id 里把它换成 `-`，展示名仍是裸 slug（README「provider 条目」）。
fn route_id(slug: &str) -> String {
    format!("{ROUTE_PREFIX}{}", slug.replace('_', "-"))
}

/// API Key 变量名：slug 转大写、`-` 换 `_`，加 `MAESTRO_` 前缀。
///
/// 两条 slug 派生到同一变量名时（`my-gateway` 与 `my_gateway`）由调用方
/// 判为整体失败——变量名撞车会让两条接入共用一把钥匙。
fn api_key_var(slug: &str) -> String {
    format!("{ENV_PREFIX}{}", slug.to_uppercase().replace('-', "_"))
}

/// 模型字段：显示名与两项上限，未设置即不写（交给 dsh 的默认值）。
///
/// `limit.max_input` 在 dsh 没有对应字段，丢弃（README「字段映射」）。
fn model_fields(model: &Model) -> ModelFields {
    ModelFields {
        id: model.id.clone(),
        name: model
            .display_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        context_window: model.limit.context_window,
        max_tokens: model.limit.max_output,
    }
}

/// 线协议 → dsh 的 `api` 取值（也是日志里用的名字）。
fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::OpenaiCompletions => "openai-completions",
        Protocol::AnthropicMessages => "anthropic-messages",
    }
}
