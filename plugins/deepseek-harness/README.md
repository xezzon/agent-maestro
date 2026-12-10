# DeepSeek Harness 插件（`plugins/deepseek-harness`）

> 状态：已实现（决策见 [ADR 0025](../../docs/adr/0025-deepseek-harness-projection-boundaries.md)，背景见 issue #150）。本文即本插件的投影合同，实现见 [`src/lib.rs`](src/lib.rs)。
>
> ⚠️ **dsh 处于 developer preview。** 本插件的决策基于 dsh `0.2.1-rc.5` 的源码与文档，投影格式另以 `0.2.2-rc.5` 复核过；dsh 不对字段语义与凭据存储格式作兼容承诺，**dsh 升级后本插件可能失效**（投影出来的字段名或 patch 形状变了，就要跟着改）。

把 Maestro 的 Provider 投影进 DeepSeek Harness（`dsh`）的**用户级** profile patch 与 harness home 的 `.env`：

| 目标文件 | 写什么 |
| --- | --- |
| `~/.dsh/profiles/<profile>/cordis.patch.yml` | `llm-pi-ai` 条目里的 `config.providers` 段：每个 Maestro Provider 一条路由 |
| `~/.dsh/.env` | 每个 Provider 的 API Key，变量名 `MAESTRO_<SLUG>` |

`config_dir` 是 `$HOME/.dsh`（manifest 静态声明），插件的所有写入都在它之下。

## provider 条目

一个 Maestro Provider 对应 `config.providers` 下一条条目，键是 **`maestro-<slug>`**（slug 里的 `_` 写作 `-`，见下）：

```yaml
- id: llm-pi-ai
  name: '@deepseek-ai/dsh-llm-pi-ai'
  config:
    providers:
      maestro-my-gateway:
        displayName: my-gateway
        api: openai-completions
        baseURL: https://api.example.com/v1
        apiKeyEnv: MAESTRO_MY_GATEWAY
        headers:
          X-Gateway-Key: gw-plain
        models:
          - id: gpt-4o
            name: GPT-4o
            contextWindow: 128000
            maxTokens: 16384
```

字段映射：

| Maestro | dsh | 说明 |
| --- | --- | --- |
| Provider 的 slug | `providers` 的键 | 带 `maestro-` 前缀（归属标记，见下）；slug 里的 `_` 写作 `-` |
| Provider 的 slug | `displayName` | 写裸 slug：模型选择器里显示用户熟悉的名字，而不是带前缀的 route id |
| 端点选择结果 | `api` | `openai-completions` 或 `anthropic-messages` |
| 端点选择结果的 Base URL | `baseURL` | **原样写入**，不做任何规整（不去末尾 `/`、不剥 `/v1`） |
| Provider 的 `custom_header` | `headers` | 名 → 值；为空则整段省略 |
| Provider 的 API Key | `apiKeyEnv` | 变量名 `MAESTRO_<SLUG>`；**API Key 为空时不写该键** |
| 模型的 id | `models[].id` | |
| 模型的显示名 | `models[].name` | 为空则不写 |
| 模型的 `limit.context_window` | `models[].contextWindow` | 未设置则不写（交给 dsh 的默认值） |
| 模型的 `limit.max_output` | `models[].maxTokens` | 未设置则不写 |
| 模型的 `limit.max_input` | —— | **dsh 没有对应字段，不投影** |

不投影的还有：能力集合（`tool_use` / `image_in` / `thinking`）、推理等级、`compat` 兼容开关与输入模态。

### 端点怎么选

沿用既有通则（ADR 0016）：界面所选协议确有端点则用它；否则只剩一个端点则用它；否则多端点且无有效选择时优先 `openai-completions`。

一条 Provider 只投影**一个**端点：dsh 的一条 route 只服务一种线协议。另一个端点**只记一条应用日志**（info 级，不进投影报告），日志里只有协议名、没有 URL。

零端点的 Provider 由宿主在映射层跳过（ADR 0016），插件不处理。

### 没有模型的 Provider

模型列表为空的 Provider **不写入**：记一条 warning 后跳过，其余 Provider 照常投影，本次投影**仍为成功**——一条 Provider 配漏了模型，不该拖垮整次投影。

## API Key

API Key 写进 `~/.dsh/.env` 的 `MAESTRO_<SLUG>` 变量（slug 转大写、`-` 换 `_`，如 `my-gateway` → `MAESTRO_MY_GATEWAY`），provider 条目用 `apiKeyEnv` 引用它。

- **不写 `~/.dsh/.credentials.yaml`**：WASI 组件拿不到 `chmod`，新建文件只能是 0644，而 dsh 要求该文件 0600；dsh 又只在首次存 key 时才创建它——插件既写不出正确的权限，还会顺手让 dsh 的 credentials 服务失活。
- 两条 slug 派生到同一个 route id 时（`my-gateway` 与 `my_gateway`），**本次投影整体失败**并点名两个 slug：route id 撞车会让两条接入共用一把钥匙（API Key 变量名也随之相同）。
- API Key 为空（本地网关）时：不写变量、不写 `apiKeyEnv`。dsh 因此不会因为缺凭据报错。

`.env` 是用户文件，插件只做**受管声明重建**：先删掉全部 `MAESTRO_` 前缀的声明（`export MAESTRO_…` 也算），再按当前 Provider 列表追加；其余内容（注释、顺序、CRLF 行尾）原样保留，仅在文件末行缺换行时补一个分隔换行；文件不存在则创建。dsh 的 dotenv 解析器允许引号值跨多行，故按「声明」而不是「物理行」切分——跨行值里出现 `MAESTRO_` 的行属于该值，不会被误删。值用单引号包裹（`.env` 里唯一能原样保住 `+ / = \ "` 的写法；Node 的 env 解析器在引号里不认转义，故含单引号的 API Key 改双引号，同时含单引号与双引号/反斜杠时无法原样表示，交给失败语义）。

> WASI 组件拿不到 chmod：插件用 tmp + rename 替换 `.env` 后，权限退回宿主默认（通常 0644）。若你手动把 `.env` 收紧到 0600，下一次投影会把它放宽，需要重新收紧。

> **API Key 改动要重启 dsh 才生效。** dsh 在启动时读 `.env`，改动不会热生效。这条没有 UI 通道，只能写在本文与 ADR 里。

## 合并与清理

`cordis.patch.yml` 用**格式保真的 YAML 编辑库**（[`yaml-edit`](https://crates.io/crates/yaml-edit)，无损语法树）维护，而不是全量解析后重新序列化。因此下列内容原样保留：

- 文件头的注释与其它 patch 条目；
- `llm-pi-ai` 条目里 `providers` 之外的 config 键（如 `retryPolicy`）；
- 用户自己手写的 provider 条目（不带 `maestro-` 前缀的）；
- 用户在 dsh 模型页新增的 provider（模型页与本插件写的是同一份 profile patch）。

`providers` 段里只剩本插件的条目时，整段按块式 YAML 重建：历史遗留的 flow 写法（例如空的 `{}`，或早期版本写出的内联 JSON 风格）不该一直沿用。段里还有用户自己的条目时就原位增删、保留他们原有的写法与注释。

每轮的动作：

1. 删掉 `llm-pi-ai.config.providers` 下**所有** `maestro-` 前缀的键；
2. 按当前 Provider 列表写入新的条目。

因此**已删除的 Provider 不留残渣**：条目与凭据变量一起消失。零 Provider 时清空全部 `maestro-` 键与 `MAESTRO_*` 变量，但保留 `llm-pi-ai` 条目与 `providers` 段。

`llm-pi-ai` 条目不存在时插入完整条目，并写 `name: "@deepseek-ai/dsh-llm-pi-ai"`——dsh 按 id 定位插件，`name` 与实际包名不符时会 warn 并跳过该条目。条目已存在时**保留它原有的 `name`**。

写入用 tmp + rename 原子替换；patch 落盘失败时 `.env` 会回滚成旧内容（原本不存在就删掉），不留「新 `.env` + 旧 patch」的中间态。回滚本身也失败、或进程在两次写盘之间中断时，仍可能留下新 `.env` + 旧 patch：这种情况下请人工检查两个文件。

## 失败语义

文件级问题 → **本次投影失败、一个文件都不碰**，错误信息是人类可读的字符串：

| 情形 | 失败原因 |
| --- | --- |
| `profiles/` 根目录不存在（dsh 未初始化） | 不算失败：创建 `profiles/<profile>/` 后照常投影 |
| `profiles/` 已存在但目标 profile 不存在 | 点名 profile，并列出 `profiles/` 下实际存在的目录名 |
| `cordis.patch.yml` 不是合法 YAML | 解析器的可读原因（含行号） |
| `cordis.patch.yml` 的顶层不是数组 | 说明 dsh 的 patch 层应当是数组 |
| `llm-pi-ai` 条目里的 `config` / `config.providers` 不是映射 | 点名是哪一段结构不对 |
| 两条 slug 派生到同一个 route id | 点名两个 slug 与撞车的 route id |
| API Key 含换行，或同时含单引号与双引号/反斜杠 | 说明 `.env` 无法原样表示该值 |

单条 Provider 的问题（模型列表为空）→ 逐条跳过，记一条 warning，其余照常投影。

**dsh 未初始化时不报失败**：`profiles/` 根目录不存在（从未跑过 dsh）时，插件创建 `profiles/<profile>/` 并写入 patch——dsh 之后初始化该 profile 时只补缺的文件，已有的 `cordis.patch.yml` 会被沿用。`profiles/` 已存在时不替用户新建 profile：目标 profile 缺失即失败并列出可用目录（防止表单把名字写错）。

## 其它约定

- **一次只覆盖一个 profile**：插件表单里的 `profile` 字段决定写 `~/.dsh/profiles/<profile>/cordis.patch.yml`，默认 `web`。名字只允许字母、数字、`.`、`-`、`_`，首字符须为字母或数字，不含 `..`，且不能是 `node_modules`（dsh 的保留目录）。
- **`$DSH_HOME` 重定向不被发现**：manifest 静态声明 `$HOME/.dsh`。dsh 自己支持用 `DSH_HOME` 改 home，本插件不跟随——用户改了 `DSH_HOME`，投影仍落在 `~/.dsh`。
- **禁用本插件不会清除已投影的条目**：禁用后宿主不调用插件，dsh 侧留着上次的投影。要清空，先把可用 Provider 减到零再投影一次，或手工删除。
- 组件**不得**把凭证（API Key、header 值）写进 `logger` 的消息——见 [crates/maestro-plugin-sdk/README.md](../../crates/maestro-plugin-sdk/README.md)。
- 错误以人类可读字符串返回，显示在投影报告中；返回相对 `config_dir` 的已写入路径列表，**patch 在前**（它是要人看的主文件，界面「打开文件」打开第一个），`.env` 在后。
