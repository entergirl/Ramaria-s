# Ramaria CLI 使用指南（3.2）

> 版本：3.2
> 适用平台：Windows 首发（源码可在 macOS / Linux 构建）
> 读者：进阶用户、脚本与 Agent 开发者
> 相关文档：[桌面使用指南](desktop-user-guide.md)、[隐私说明](privacy-notice.md)、[默认配置模板](../config/default.toml)

`ramaria` 是 Ramaria 的命令行入口，覆盖首次配置、对话、记忆查询、导入导出、人格与规则管理、社交通道维护、MCP 服务端与评测。CLI 与桌面共用同一套服务层实现，默认使用同一份数据目录。

---

## 1. 安装与运行

### 1.1 独立 CLI 包

发行页除桌面安装包外，另提供 `Ramaria_<版本>_cli_x64.zip`：

1. 解压到任意目录（例如 `C:\Tools\Ramaria`）；
2. 直接运行 `ramaria.exe`，无需安装、无需加入 PATH；
3. 需要全局命令时，可自行把解压目录加入 PATH。

桌面安装器不捆绑 CLI、不写 PATH。MCP 客户端配置请填写解压后的绝对路径。

### 1.2 从源码构建

前置要求：

- Rust 1.88 及以上；
- Windows 需要 Visual Studio Build Tools（MSVC 工具链）；
- 无需 Node.js（前端构建不属于 CLI）。

```bash
cd <仓库根目录>/main
cargo build -p ramaria-cli
# 调试二进制：target/debug/ramaria.exe
# 发布构建：cargo build -p ramaria-cli --release
```

### 1.3 数据库路径与首次配置

CLI 的数据库路径按以下顺序解析，命中即停：

1. `--db <PATH>`；
2. `RAMARIA_DB_PATH`；
3. `RAMARIA_DATA_DIR` 目录下的 `ramaria.db`；
4. `%APPDATA%\Ramaria\data\ramaria.db`。

CLI **不再**默认读取当前工作目录的 `data/ramaria.db`。需要与桌面共享记忆时，用 `--db` 指向桌面库：

```bash
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" status
```

全新库可直接由 CLI 完成首次配置：

```bash
ramaria --db "C:\Ramaria\data\ramaria.db" setup --provider deepseek --model deepseek-chat
```

`setup` 由服务层统一写入配置与完成标记；配置完成后 `ask` / `chat` 即可使用，不再要求先打开桌面。

---

## 2. 全局约定

### 2.1 全局选项

| 选项 | 说明 |
|------|------|
| `--db <PATH>` | 数据库文件路径；缺省按 §1.3 解析。建议脚本始终显式传入绝对路径。 |
| `--json` | 全局 JSON 信封：stdout 仅输出 `{"ok":true,"data":…}` / `{"ok":false,"error":{…}}`。`setup` / `chat` 为交互式命令，不支持该选项。 |
| `--yes` | 自动确认隐私、删除、导入等确认点；非 TTY 且未传 `--yes` 时不挂起，直接失败并提示。 |
| `--quiet` | 抑制 stderr 的 info / success / warn 提示，仅保留错误输出。 |

`--db` 是全局选项，建议放在子命令之前：

```bash
ramaria --db "C:\path\to\ramaria.db" memory l1
```

### 2.2 输出与退出码

- stdout 只输出数据；状态、提示与警告走 stderr。
- 文本模式适合人读；`--json` 适合脚本与 Agent。
- 时间戳在 `--json` 中统一为 ISO-8601 UTC（如 `2026-12-06T08:00:00Z`）。
- 退出码：

| 退出码 | 含义 |
|---|---|
| `0` | 成功 |
| `2` | 参数错误（clap） |
| `3` | LLM / 嵌入 / 存储后端不可用（可重试类） |
| `4` | 业务校验失败（参数不合法、隐私拒绝、缺少运行 id 等） |
| `1` | 其它失败（配置、序列化、IO、导入格式等） |

`ask --json` 是**事件流**，不是全局信封：每行一个 `{"type":"delta|done|error",…}`。流中出现错误事件时进程会以非零码退出。

### 2.3 环境变量

| 变量 | 作用 |
|---|---|
| `RAMARIA_DB_PATH` | 覆盖 CLI 的 `--db` 默认值（显式 `--db` 优先）。 |
| `RAMARIA_DATA_DIR` | 数据根目录；CLI 默认库位于其下的 `ramaria.db`，`persona reload` 也在该目录查找 `personas/`。 |
| `RAMARIA_API_KEY` | `setup` 的线上 API Key 输入，避免写入 shell 历史。 |
| `RUST_LOG` | 日志级别：`error` / `warn` / `info` / `debug` / `trace`，默认 `info`。 |

---

## 3. 快速开始

### 3.1 使用桌面库

```bash
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" status
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" ask "用一句话介绍你自己"
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" chat
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" memory l1
```

### 3.2 全新库

```bash
# 非交互配置；嵌入模型可省略，省略时向量通道降级
ramaria --db "C:\Ramaria\data\ramaria.db" setup \
  --provider deepseek --model deepseek-chat --api-key <key>

ramaria --db "C:\Ramaria\data\ramaria.db" ask "你好"
```

`setup --no-validate` 只跳过末尾健康探测，配置与完成标记照常写入。嵌入模型路径可用 `--embedding-path` 指定，也可在 `config.toml` 中设置。

### 3.3 常用任务

```bash
# 导入 QQ 聊天记录
ramaria --db <库路径> import qq --file chat.json --deep

# 续跑中断的导入后处理
ramaria --db <库路径> import continue --export-root "C:\path\to\exports"

# 导出会话
ramaria --db <库路径> export markdown --output memories.md

# 诊断导出
ramaria --db <库路径> diagnostics --output diag.zip
```

---

## 4. 命令参考

### 4.1 对话

#### `ramaria setup` — 首次配置

```bash
ramaria --db <库路径> setup
ramaria --db <库路径> setup --provider deepseek --model deepseek-chat --api-key <key>
ramaria --db <库路径> setup --provider openai --base-url https://api.openai.com/v1 --no-validate
```

| 参数 | 说明 |
|---|---|
| `--provider` | `lmstudio` / `lm_studio` / `lm-studio` / `deepseek` / `openai`；给出即转非交互。 |
| `--base-url` | 服务地址；缺省用 provider 默认值。 |
| `--model` | 模型标识；缺省用 provider 默认模型。 |
| `--api-key` | 线上 API Key；也可用 `RAMARIA_API_KEY`。 |
| `--embedding-path` | 本地嵌入模型目录；缺省保留已保存路径。 |
| `--no-validate` | 跳过末尾 LLM 健康探测；配置与完成标记照常写入。 |

- 不支持 `--json`。
- API Key 只进 Windows 凭据管理器，不写入 `config.toml`。
- 首次线上调用仍需隐私确认。

#### `ramaria ask` — 单条消息

```bash
ramaria ask "今天天气怎么样"
ramaria ask "介绍一下你自己" --persona rama-0001
ramaria ask "你好" --session <UUID>
ramaria ask "用一行话解释什么是 Rust" --no-stream
ramaria ask "今天心情如何" --json
```

| 参数 | 说明 |
|---|---|
| `<MESSAGE>` | 用户消息，可多词。 |
| `--persona <UID>` | 目标人格；缺省用默认对话人格。 |
| `--session <UUID>` | 复用已有会话；不指定则新建。 |
| `--no-stream` | 等待完整回复后一次性输出。 |
| `--json` | 事件流输出；`--no-stream --json` 聚合为单个 `done`。 |

默认流式；`||` 在文本模式下替换为换行。空回复按错误处理。

#### `ramaria chat` — 交互式 REPL

```bash
ramaria --db <库路径> chat
```

| 内置命令 | 作用 |
|---|---|
| `/exit`、`/quit`、`/q` | 退出；退出时关闭活跃会话并触发 L1 摘要 |
| `/save` | 保存并关闭当前会话，下一条消息自动开始新会话 |
| `/clear` | 清屏（不会新建会话） |
| `/help`、`/?` | 显示帮助 |

- 启动时创建新会话；空闲超过 `[session].l1_idle_minutes`（默认 10 分钟）后自动关闭并重建。
- `chat` 不支持 `--json`。

### 4.2 记忆

#### `ramaria memory` — 查看分层记忆

```bash
ramaria memory                    # 默认 L1
ramaria memory l2                 # L2 事件
ramaria memory events             # L2 别名
ramaria memory l3                 # L3 画像
ramaria memory profile            # L3 别名
ramaria memory --persona rama-0001 --limit 20 --offset 0
```

- 层级别名：`l1`↔`summary`、`l2`↔`events`、`l3`↔`profile`。
- L1 时间行按**发生时间**显示；`--json` 条目含 `occurred_at`，并保留 `created_at`。
- L2 / L3 默认只展示 `active` 条目；L3 候选条目不注入、不展示。
- `--limit` 1–500；`--offset` 用于分页。

#### `ramaria blocks` — 话语块管理（`utt` 为别名）

```bash
ramaria blocks rebuild
ramaria blocks rebuild --force
ramaria utt rebuild
```

- `rebuild`：增量重建全部会话的话语块，并刷新检索索引。
- `--force`：先清空全部旧块再按当前 `[utt]` 参数全量重切；修改切分参数后必须使用。
- `[utt].enabled = false` 时跳过重建并返回空统计。

#### `ramaria index` — 索引重建

```bash
ramaria index rebuild
ramaria index rebuild --json
```

- 在当前进程内同步重建 BM25、向量与图谱索引，完成后输出文档数与耗时（文档数为 L1 + L2，不含 utt 块）。
- 索引状态由 `IndexStatus` 单独表达；桌面端的重建是后台任务并发送 `index-progress`，CLI 这里是同步命令。
- `--json` 输出 `doc_count` / `state` / `elapsed_ms`。

### 4.3 数据

#### `ramaria import` — 聊天记录导入

只支持 QQChatExporter v6.x 导出的 JSON；TXT、PCQQ 与 Telegram 导出不在当前范围。

```bash
# 快速导入：L0 + 图片理解 + L1
ramaria import qq --file chat.json

# 深度导入：再加 L2 事件与 L3 画像级联
ramaria import qq --file chat.json --deep

# 仅解析预览，不写库
ramaria import qq --file chat.json --dry-run

# 指定双方画像
ramaria import qq --file chat.json \
  --persona-self-name "我的昵称" \
  --persona-other-name "对方昵称" \
  --persona-other-uid "char-123456789"

# 只处理某一侧
ramaria import qq --file chat.json --side other
```

| 参数 | 说明 |
|---|---|
| `--file <PATH>` | 导出 JSON 路径；支持中文路径。 |
| `--deep` | 深度导入：L0 → 图片理解 → L1 → L2 → L3。 |
| `--dry-run` | 只解析并输出结构化预览，不写数据库。 |
| `--persona <NAME>` | 导出者画像名称（向后兼容，等同 `--persona-self-name`）。 |
| `--persona-self-name <NAME>` | 导出者画像名称。 |
| `--persona-self-uid <UID>` | 导出者 UID；缺省按 `user-` 前缀生成。 |
| `--persona-other-name <NAME>` | 对方画像名称。 |
| `--persona-other-uid <UID>` | 对方 UID；缺省按 `char-` 前缀生成。 |
| `--side <self\|other\|both>` | 导入侧过滤，默认 `both`。 |
| `--gap <MINUTES>` | 会话切割间隔，默认 10 分钟。 |
| `--no-report` | 不输出解析报告（报告含导出者 / 对方标识，默认掩码版）。 |
| `--force` | 跳过确认（等同 `--yes` 双保险）。 |

导入流程：解析 → 报告 → 确认 → L0 写入 → 导入后处理（图片理解 → L1 → 深度级联）。快速导入保留记录并生成摘要，只跳过 L2/L3；重复消息按导入指纹去重。图片理解能力不可达时附件保持待处理，可稍后续跑。

#### `ramaria import continue` — 续跑导入后处理

```bash
ramaria import continue --export-root "C:\path\to\exports"
ramaria import continue --export-root "D:\exports" --export-root "E:\exports" --yes
ramaria import continue --no-reset-skipped --limit 100 --no-cascade
```

| 参数 | 说明 |
|---|---|
| `--export-root <PATH>` | 导出目录，可重复传入；用于图片定位与按 md5 反查。缺省时跳过附件回补，仅补 L1 与级联。 |
| `--no-reset-skipped` | 不重置历史「已跳过」附件，只处理当前待处理项。 |
| `--limit <N>` | 本次最多补跑的会话数；`0` = 不限。 |
| `--no-cascade` | L1 补跑后不触发 L2/L3 级联。 |
| `--yes` | 跳过确认。 |

可重复执行；已完成的图片理解与摘要会自动跳过。

#### `ramaria export` — 导出会话

```bash
ramaria export                    # JSON，默认路径 exports/export_<时间戳>.json
ramaria export markdown           # Markdown（也接受 md）
ramaria export --persona rama-0001 --output ./memories.json
ramaria export --redact --output ./redacted.json
```

| 参数 | 说明 |
|---|---|
| `[format]` | 位置参数：`json` / `markdown` / `md`，默认 `json`。 |
| `--persona <UID>` | 按人格筛选会话，并附加该人格的未吸收 L1 摘要段。 |
| `--output <PATH>` | 输出路径；缺省 `exports/export_<时间戳>.<ext>`；`-` = stdout；裸文件名按当前目录处理。 |
| `--redact` | 消息正文与 L1 摘要替换为 `<N chars>`，其余字段不变。 |

**导出范围**：会话与消息；`--persona` 时附 L1 摘要。**不包含** L2/L3、知识事实、人格定义与向量。要完整备份，请复制 `ramaria.db` 与相关目录。

### 4.4 管理

#### `ramaria session` — 会话管理

```bash
ramaria session list --limit 20 --offset 0
ramaria session show <UUID>
ramaria session delete <UUID> --force
ramaria session summarize <UUID> --progressive
```

| 子命令 | 说明 |
|---|---|
| `list` | 列出会话、时间、消息数；活跃会话单独标注。 |
| `show` | 按时间顺序显示消息。 |
| `delete` | 删除会话及其消息、关联 L1；不可逆，非 TTY 需 `--yes` 或 `--force`。 |
| `summarize` | 为指定会话重新生成 L1；`--persona` 可选，`--progressive` 走渐进式重摘要（未触发阈值时回退单段）。 |

#### `ramaria config` — 配置管理

```bash
ramaria config list
ramaria config get provider
ramaria config set provider deepseek
ramaria config set base_url https://api.deepseek.com/v1
ramaria config set temperature 0.7
ramaria config set max_tokens 2048
ramaria config set api_key sk-...
ramaria config set embedding_model_path "D:\models\bge-small-zh-v1.5"
ramaria config set utt.theta_gap_minutes 30
```

| 子命令 | 说明 |
|---|---|
| `list` | 显示后端配置、状态与 settings 表；API Key 遮蔽。 |
| `get <KEY>` | 支持 `provider` / `base_url` / `model_id` / `temperature` / `max_tokens` / `api_key` / `state` / `embedding_model_path`，以及 `utt.*` / `bridge.*` 与 settings 键。 |
| `set <KEY> <VALUE>` | 支持相同键面；`utt.*` / `bridge.*` 走文件 + DB 双写。 |

- `api_key` 只写 Windows 凭据管理器，不落配置文件；本地 provider 会提示无需 API Key。
- `utt.*` / `bridge.*` 走文件 + DB 双写；桌面端需重启应用。
- 切换线上 provider 后需重新完成隐私确认。

#### `ramaria persona` — 人格管理

```bash
ramaria persona list
ramaria persona show
ramaria persona reload --uid rama-0001
ramaria persona import preset.toml --dry-run
ramaria persona import preset.json --into rama-0001 --no-ai
ramaria persona export rama-0001 --out rama.toml
ramaria persona export rama-0001 --with-examples
ramaria persona prompt rama-0001
ramaria persona prompt rama-0001 --input "今天有点累"
ramaria persona allow-inference rama-0001 --label openness
ramaria persona infer rama-0001
ramaria persona infer rama-0001 --all-events
```

| 子命令 | 说明 |
|---|---|
| `list` | 结构化列人格（uid / 名称 / kind / 来源），支持 `--limit` / `--offset`。 |
| `show` | 显示全部人格摘要。 |
| `reload` | 扫描 `personas/` 目录同步到 DB；`--uid` 只重载一个。 |
| `import` | 导入 persona.toml 超集或 SillyTavern 卡（`.json` / `.png`）；`--dry-run` 预览、`--into` 合并、`--no-ai` 关闭自由文本拆解。 |
| `export` | 导出人格为预设 TOML；默认不含对话示例，`--with-examples` 才包含真实示例。 |
| `prompt` | 只读查看 System Prompt；缺省为静态段，`--input` 走含召回的全量预览。 |
| `allow-inference` | 允许推断管线接管该人格的手工画像；`--label` 可重复，缺省全部。 |
| `infer` | 从既有事件强制重跑画像层，不重建消息 / L1 / L2；`--all-events` 连同已吸收事件一起读取。 |

- 导入不保证 LLM 拆解成功：拆解失败或隐私未确认时，原文保留在人格配置里，人格照常建成。
- 桌面端的人格文件在安装资源 `config/personas`；CLI `reload` 按 `RAMARIA_DATA_DIR/personas`、`config/personas` 的顺序探测。

#### `ramaria rule` — 行为规则

```bash
ramaria rule list --persona rama-0001
ramaria rule show 3
ramaria rule import rules.json
ramaria rule edit 3 --reaction "先共情再给建议" --avoid "敷衍,讲大道理"
ramaria rule enable 3
ramaria rule disable 3
ramaria rule delete 3 --force
ramaria rule evidence 3
ramaria rule relearn --persona rama-0001
ramaria rule clusters --persona rama-0001 --theta-nb 0.6
```

- `edit` 后规则转 Manual 强锚点，并写 S1 反馈。
- `delete` 是 CLI 独有的破坏性操作；桌面规则页不提供删除与重新推断。
- `relearn` 基于全部事件重新聚类并替换 Auto 规则；`clusters` 只读统计聚类结构，不写库、不调 LLM。
- `evidence` 只返回结构化字段与摘要，不返回原文与完整提示词。

#### `ramaria style` — 表达层统计

```bash
ramaria style update --persona rama-0001
```

基于全部消息重算五维统计，并生成 / 替换自动风格规则；适用于没有封存来源的导入人格。

#### `ramaria channel` — 社交通道

```bash
ramaria channel status
ramaria channel bindings
ramaria channel bind qq "c2c:10001" --persona char-0001 --enable --allow-proactive
```

- 连接由桌面托管；CLI 只做配置与绑定维护，不启动常驻服务。
- `bind` 的 `--enable` / `--disable`、`--allow-proactive` / `--deny-proactive` 互斥。
- 凭据不提供 CLI 明文入口，请在桌面「设置 → 社交与接入」填写。

#### `ramaria sticker` — 表情资产

```bash
ramaria sticker add cat.png --description "猫猫" --tag 可爱
ramaria sticker list
ramaria sticker update 1 --description "坏笑" --tag 摸鱼
ramaria sticker remove 1
```

- 资产文件复制到数据库同级的 `stickers/`；`remove` 同时删除文件。
- 单张资产上限 20 MB；社交出站图片上限 8 MB；未命中降级为纯文字。
- 本地对话不使用表情资产；Telegram 出站附件未实现（表情按文本占位降级）。
- 当前没有表情管理界面，仅 CLI。

#### `ramaria fact` — 知识事实（只读）

```bash
ramaria fact list --persona rama-0001 --field interests
ramaria fact show 12
```

- 只列 `active` 事实；`--field` 可取 `basic_info` / `personal_status` / `interests` / `social` / `history` / `recent_context` / `speaking_style`。
- `show` 含完整版本链；双端不提供删除。

#### `ramaria keyword` — 关键词词典

```bash
ramaria keyword list
ramaria keyword show 工作压力
ramaria keyword seed 职场焦虑 工作压力
ramaria keyword alias list
ramaria keyword alias confirm 职场焦虑
ramaria keyword alias reject 职场焦虑
```

- `seed` 幂等注入规范词，不递增使用计数。
- `alias confirm` 把待确认别名合并到建议规范词；`reject` 晋升为独立规范词。
- **不要对 `keyword_pool` 执行 VACUUM**：别名指向隐式 rowid。

#### `ramaria diagnostics` — 诊断导出

```bash
ramaria diagnostics
ramaria diagnostics --output .\diag.zip
ramaria diagnostics --redact --output .\diag.zip
```

- 打包最近 1000 行日志、`config.toml`、schema 信息与系统信息。
- 始终脱敏：API Key 替换为 `[REDACTED]`；日志中的消息类字段替换为字符数；绝对路径只留文件名。
- `--redact` 为脚本统一传参兼容，幂等。
- 输出路径会做规范化与符号链接检查，拒绝根目录 / 盘符裸路径。

### 4.5 高级

#### `ramaria status` — 状态探活

```bash
ramaria status
ramaria status --json
```

输出应用状态、provider、Base URL、模型、温度、最大输出 token、数据库路径与版本；不访问 LLM，不触发网络。

#### `ramaria mcp` — MCP 服务端

```bash
ramaria --db "%APPDATA%\Ramaria\data\ramaria.db" mcp serve
```

- 以 stdio 启动 MCP 服务端，七个工具：`memory_recall` / `chat_send` / `chat_ingest` / `persona_list` / `persona_get` / `chat_history` / `privacy_confirm`。
- 门禁取自 `[mcp]`：`enabled`（默认关闭）/ `allow_ingest` / `allow_seal` / `allowed_personas` / `allow_raw_text` / `max_items` / `max_chars`。
- stdout 只承载协议消息，日志走 stderr；退出时最多等待在途任务 15 秒。
- 客户端配置应使用 CLI 的绝对路径，并在参数中显式带 `--db`。
- 配置或凭据改动后需重启客户端连接。

#### `ramaria eval` — 评测（开发者，dev-only）

`ramaria eval` 不随安装包发布，需要本地语料与模型；无子命令时进入评测台（TUI，非 TTY 回退行模式）。

```bash
# 评测台：沙盒默认继承当前配置；也可指定独立后端
ramaria eval
ramaria eval --backend local --base-url http://localhost:1234/v1 --model <model>

# 批量运行 / 判分 / 报告
ramaria eval run --corpus lifebench --matrix matrix.toml --output .eval/runs/run1
ramaria eval score <run_id>
ramaria eval report <run_id> --oracle <oracle_run_id> --compare <baseline_run_id>

# 语料、基线、oracle、冻结与比较
ramaria eval corpus verify lifebench --language zh
ramaria eval baseline --corpus lifebench --tier u10-y1 --language zh
ramaria eval oracle <run_id> --pipeline oracle-raw-1600
ramaria eval freeze --run <run_id> --run <run_id>
ramaria eval compare <left_run_id> <right_run_id>
```

| 子命令 | 用途 |
|---|---|
| `run` | 按语料与矩阵批量运行；`--corpus` / `--matrix` / `--output`。 |
| `corpus verify` | 校验本地语料完整性；`--language` 可限中文或英文。 |
| `baseline` | 生成基线库与指纹；`--corpus` / `--tier` / `--language` / `--artifacts`。 |
| `score` | 对已有运行判分；`--no-judge` 只产出确定性指标。 |
| `report` | 生成报告；`--oracle` 指定 oracle 运行，`--compare` 可重复。 |
| `oracle` | 以预置上下文跑压缩层 oracle；`--pipeline` 取 `oracle-l1` / `oracle-l1+evidence` / `oracle-raw-1600` / `oracle-raw-full`。 |
| `freeze` | 重算并冻结可答题集；`--run` 必填，`--check` 只核对不写盘。 |
| `compare` | 两次已判分运行的逐题配对比较；`--ignore-budget` 按档位与管线配对。 |
| `scale` | 单基线库规模测量；`--target` 必填，可调冷跑 / 热跑次数与查询。 |
| `l2-rerun` | 在基线副本上重置 L2 并重跑事件提取；`--target` 必填，`--batch-by` 取 `l1-count` / `session`。 |

- 评测命令会真实调用 LLM；线上后端需完成隐私确认（`--yes`）。
- 语料、基线库与运行产物只写入评测根（默认 `.eval/`），不写用户库、不继承用户配置。
- 完整判定线、产物结构与统计口径见 [架构决策](../../docs/dev/00-architecture/arch-decisions.md) §14。

---

## 5. 数据与配置

### 5.1 数据库与目录

| 项 | CLI 默认 | 桌面默认 |
|---|---|---|
| 数据库 | `%APPDATA%\Ramaria\data\ramaria.db`（可用 `--db` / `RAMARIA_DB_PATH` / `RAMARIA_DATA_DIR` 覆盖） | `%APPDATA%\Ramaria\data\ramaria.db` |
| 配置 | 数据库同目录 `config.toml` | `%APPDATA%\Ramaria\data\config.toml` |
| 日志 | stderr（CLI 不写桌面日志文件） | `%APPDATA%\Ramaria\data\logs\ramaria.log` |
| 凭据 | Windows 凭据管理器 | Windows 凭据管理器 |

- CLI 与桌面默认使用同一份数据目录；需要隔离时用 `--db` 指向另一份库。
- `config.toml` 与 DB 双写，以文件为准；CLI 启动时会做一致性校验并回写 DB。
- API Key 只进 Windows 凭据管理器，不写入 `config.toml`、不进入日志。

### 5.2 重建库（3.2 起）

3.2 是单基线、无升级器：`schema_version=5`，3.1 及更早的库不读、不迁移、不自动删除。

1. 备份旧库与 `config.toml`；需要时先 `export` / `diagnostics`。
2. 删除目标 `ramaria.db`（或换 `--db` 路径）；首次启动自动按 v5 基线建库。
3. 重新导入 QQ 记录，按需执行 `blocks rebuild` / `rule relearn` / `style update`。
4. 核对消息、L1、L2、L3、知识与导入统计。

> 旧 `assistant.db` 可保留作备份，当前版本不会读取或删除。
>
> 全新库可直接用 `ramaria setup` 完成配置，不必先打开桌面。

---

## 6. 兼容与别名

| 变更 | 说明 |
|---|---|
| `utt` → `blocks` | canonical 名称是 `blocks`（如 `ramaria blocks rebuild`），`utt` 保留为别名。 |
| `memory` 层级别名 | `l1`↔`summary`、`l2`↔`events`、`l3`↔`profile`。 |
| `--json` | 全局信封；`ask --json` 是事件流；`setup` / `chat` 不支持。 |
| 库文件 | `assistant.db` → `ramaria.db`；不提供升级器。 |
| CLI 默认库 | 由工作目录 `data/ramaria.db` 改为 §1.3 解析链；旧脚本请显式传 `--db`。 |
| 索引状态 | 删除 `AppState::Indexing`；桌面用 `IndexStatus` + `index-progress`，CLI `index rebuild` 同步执行。 |
| 线上记忆注入 | 已删除 `[backend].online_memory_injection`；线上后端恒注入记忆。 |
| 关键词层 | `[retrieval].enable_keyword_fuzzy` 独立控制关键词语义层；`enable_vector` 只控文档向量。 |
| 评测 | `probe` 命令已移除，能力迁入 `ramaria eval`。 |

---

## 7. 故障排查

| 现象 | 处理 |
|---|---|
| `ask` / `chat` 提示尚未就绪 | 该库尚未完成配置；运行 `ramaria setup` 或使用已配置的库。 |
| `ramaria` 命令找不到 | 使用 CLI zip 解压目录中的 `ramaria.exe` 或绝对路径；安装器不随带 CLI。 |
| 打开了错误的数据库 | 缺省库是 `%APPDATA%\Ramaria\data\ramaria.db`；旧脚本需显式 `--db`，或设置 `RAMARIA_DB_PATH`。 |
| MCP 客户端没有工具 | 确认客户端配置使用 CLI 绝对路径、`[mcp].enabled` 已打开；修改后重启客户端。 |
| MCP 召回为空 | 配置片段必须含 `--db` 桌面库路径；客户端工作目录不确定，缺省会打开另一份库。 |
| 社交消息无回复 | 检查桌面通道是否启动、绑定是否放行；群聊需 @ 或回复；凭据改动后重新启停通道。 |
| 导出报路径错误 | 裸文件名按当前目录处理；检查父目录是否存在、是否有写权限；拒绝根目录 / 盘符裸路径。 |
| 导入解析失败 | 只支持 QQChatExporter v6.x JSON；先 `--dry-run` 验证数据源。 |
| 索引重建很慢 | CLI 为同步全量重建；大库建议在桌面端用后台重建，或对副本库操作。 |
| 启动提示数据库版本不兼容 | 3.2 只读 `schema_version=5`；备份后删除或改名旧库，再重新导入。 |

---

## 8. 参考

- [桌面使用指南](desktop-user-guide.md)
- [隐私说明](privacy-notice.md)
- [默认配置模板](../config/default.toml)
- [新手引导](getting-started.md)
- 问题反馈：[GitHub Issues](https://github.com/entergirl/Ramaria-s/issues)
