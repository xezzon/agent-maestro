# 0025: DeepSeek Harness 插件的投影落点与归属标记

新增内置插件 `deepseek-harness`（issue #150），把 Maestro 的 Provider 投影进 DeepSeek Harness（`dsh`，developer preview）的自定义模型接入。dsh 侧的接入要写两处：`~/.dsh/profiles/<profile>/cordis.patch.yml` 里 `llm-pi-ai` 插件的 `providers` 段，以及 dsh 自己的凭据存储。三条边界选择此前都有多种合理写法，各自都会被后续的清理与合并逻辑放大，故在此记下。

决策基于 dsh `0.2.1-rc.5` 的源码与文档，投影格式另以 `0.2.2-rc.5` 复核过。

## 一、为什么写 profile 的 patch，而不是 home 级 patch

dsh 的 patch 层有 home 级（`$DSH_HOME/cordis.patch.yml`）与 profile 级（`$DSH_HOME/profiles/<profile>/cordis.patch.yml`）两处，应用顺序是 bundle patch → profile patch → **home patch** → 命令行 overlay：**home 级后应用、优先级更高**。**决定只写 profile 级**，且落点由插件表单的 `profile` 字段决定（默认 `web`）。

理由是 patch 的替换语义：dsh 的 patch 对目标条目的 `config` 是**整段替换而非深合并**。home 级 patch 一旦带上 `llm-pi-ai` 的 `config`，就会把 profile 层里用户与 dsh 模型页写入的整段配置顶掉——用户在 dsh 模型页配的 provider 会凭空消失，且模型页保存时会直接报错（它读到的 `config` 与它想写的不一致）。profile 级落点把爆炸半径限制在一个 profile 内：影响别的 profile 不会，用户切 profile 时看到的配置互不干扰。反过来也要承认：用户若已在 home 级 patch 里写了 `llm-pi-ai` 的 `config`，它会覆盖本插件的 profile 输出，本插件既无法阻止也不去改写那份文件。

代价是一次投影只覆盖一个 profile：想在 `web` 与 `cli` 两个 profile 里都用同一批 Provider，得改表单里的 `profile` 各投影一次。这条限制写进插件 README。

另一条被否决的路子是**发现并跟随 `$DSH_HOME`**：dsh 支持用环境变量把 home 指到别处，跟随它意味着插件得在运行时探测环境变量、且要处理「环境变量指向的目录不存在」这类情形。但 manifest 的 `config_dir` 是**静态声明**的（ADR 0011 / 0022），宿主据此预开放唯一写入面；插件在组件内读不到宿主的进程环境变量，也无权再开别的写入面。跟随 `$DSH_HOME` 只能靠宿主新增能力，超出本次范围。故 `$DSH_HOME` 重定向不被发现：manifest 声明 `$HOME/.dsh`，投影恒落在那里。

## 二、为什么 provider id 带 `maestro-` 前缀

一个 Maestro Provider 在 dsh 侧对应 `config.providers` 下的一条 route，键写作 **`maestro-<slug>`**（slug 里的 `_` 写作 `-`）。

dsh 的 provider route 集是**结构性的**：用户在 dsh 模型页新增的 provider 与 Maestro 投影的 provider 落在同一份 profile patch 的同一个 `providers` 段里，两者共享一个键空间。若 Maestro 直接用裸 slug 当键，一次「删掉已删除的 Provider」式的清理就会连用户手写的条目一起删掉——插件无法区分「这条是我写的」与「这条是用户写的」。带前缀即归属标记：清理只删 `maestro-` 前缀的键，其余一律不动。dsh 侧的 provider 因此与 Maestro 侧的 Provider 一一对应且可辨认。

前缀同时把 Maestro 的 slug 字符集收进 dsh 的 route id 语法（`[a-z][a-z0-9-]*`）：Maestro 的 slug 还允许下划线，route id 里把它写作 `-`（`my_gateway` → `maestro-my-gateway`），展示名仍是裸 slug。route id 与 API Key 变量名都由 slug 派生且一一对应，故撞名只需挡一次。slug 里的下划线不被 dsh 的**凭据记录**语法接受，但本插件不签入 dsh 的凭据存储（API Key 走 `apiKeyEnv` 指向的环境变量），故那条语法不参与。

曾考虑并否决的形态：**不加前缀，靠别的方式区分归属**——例如在条目里写一个 `source: maestro` 之类的标记字段。dsh 的 provider 配置对未知字段是原样保留、不校验的，但那是「不报错」而不是「不参与语义」：一旦 dsh 哪天开始校验未知字段，标记字段就会变成故障点；而前缀是键名的一部分，dsh 本来就要读它，不存在被校验的风险。**用 Provider 的 slug 原样当键**——见上，清理会误伤用户条目。**把 Maestro 的条目写到另一个键空间**（如 `maestroProviders`）——dsh 不读那个键，provider 不会出现在模型选择器里，整个投影失去意义。

## 三、为什么 API Key 落 `.env`，而不是 `.credentials.yaml`

API Key 写进 `~/.dsh/.env` 的 `MAESTRO_<SLUG>` 变量，provider 条目用 `apiKeyEnv` 引用变量名。**不写 `~/.dsh/.credentials.yaml`**。

dsh 有自己的凭据存储（`.credentials.yaml`），但插件写不出它想要的样子：WASI 组件拿不到 `chmod`，新建文件只能是 0644，而 dsh 要求该文件 0600；dsh 又只在**首次存 key 时**才创建它，插件抢先建出来会让 dsh 的 credentials 服务失活（它见到已存在的文件就不再按自己的方式写）。两害相权，`.env` 是唯一插件能安全落笔的地方：它是普通的 dotenv 文件，权限宽松也不影响，且 dsh 启动时由 `process.loadEnvFile` 读进进程环境，`apiKeyEnv` 正是按环境变量名解析的。

`.env` 的代价有三条，都写进插件 README：`.env` 在启动时被读进环境，**API Key 改动要重启 dsh 才生效**；`.env` 里落着明文，权限比 `.credentials.yaml` 宽；插件用 tmp + rename 替换 `.env`，而 WASI 拿不到 chmod，替换后文件权限退回宿主默认（通常 0644）——用户手动收紧过 `.env` 的，下一次投影会把它放宽，需要重新收紧。

曾考虑并否决的形态：**为插件新增「预创建私有文件」的宿主能力**（让宿主以 0600 建好 `.credentials.yaml` 再交给插件写）——那是为一种接入方式给宿主开特例，且 `.credentials.yaml` 的内容格式属于 dsh 的凭据服务，插件写进去未必被它认。**把 API Key 直接写进 patch 文件**（如 `apiKey: sk-…`）——patch 文件是用户随时会翻、会贴到 issue 里的普通文本文件，明文 API Key 落进去等于泄露；ADR 0002 的「真值只在密钥链」也是同一条红线在 dsh 侧的对应要求。**用 dsh 的凭据服务 API 让 dsh 自己存**——插件是离线批处理，没有 dsh 进程可对话。
