# vibe-loop

运维管理 AI 做 vibe-coding 的事件驱动 agent-loop 中台。Rust 写成，单个可执行文件，不需要 Node.js。

目前是内核第一版：事件进来排成一轮，执行进程领走，调用本机命令行 agent，跑完交回执；等人回答或等到复查时间，再开下一轮。

## 进程

- `vibe-loop hub`：中台。监听 HTTP（默认 `127.0.0.1:4780`），保存状态。
- `vibe-loop worker`：执行进程。向中台领活，子进程启动 agent，定期报告还在跑，把回执交回中台。

两个进程通过 HTTP 通信，请求带 `Authorization: Bearer <token>`。token 在首次启动中台时生成，写在数据目录的 `config.toml`。

## 数据目录

默认 `~/.vibe-loop/`，可用环境变量 `VIBE_LOOP_HOME` 改。

- `config.toml`：配置
- `hub.db`：SQLite。`facts` 是只追加的事实日志，`snapshot` 是当前状态。两者在同一个事务里写。启动时读快照，再用快照之后的日志补齐；快照坏了就从头重放日志。
- `runs/<轮次>/`：每轮的资料 `context.json`、提示词、agent 输出。

## 命令

完整参数与示例见 [CLI 参考](docs/cli.md)。

| 命令 | 作用 |
|---|---|
| [`init`](docs/cli.md#init) | 写默认配置（已有时不覆盖） |
| [`hub`](docs/cli.md#hub) | 启动中台 |
| [`worker`](docs/cli.md#worker) | 启动执行进程 |
| [`emit`](docs/cli.md#emit) | 送一条事件进中台 |
| [`run`](docs/cli.md#run) | 立即让一条规则跑一轮 |
| [`stop`](docs/cli.md#stop) | 停止一轮 |
| [`poll`](docs/cli.md#poll) | 轮询一次 GitLab / GitHub |
| [`answer`](docs/cli.md#answer) | 回答待决定的问题 |
| [`resolve`](docs/cli.md#resolve) | 把还开着的卡片结案 |
| [`pause`](docs/cli.md#pause) | 暂停一条规则 |
| [`resume`](docs/cli.md#resume) | 恢复一条规则 |
| [`replay`](docs/cli.md#replay) | 补跑暂停期间跳过的事件 |
| [`status`](docs/cli.md#status) | 看事件、轮次、卡片、复查 |
| [`wakeups`](docs/cli.md#wakeups) | 按叫醒原因看轮次与用量 |
| [`runs`](docs/cli.md#runs) | 分页列出做完的轮次 |
| [`why`](docs/cli.md#why) | 看某一轮的来龙去脉 |
| [`verify`](docs/cli.md#verify) | 核对日志重算状态与当前状态 |
| [`check`](docs/cli.md#check) | 检查配置 |
| [`rules`](docs/cli.md#rules) | 解释配置（规则与 Agent） |
| [`dingtalk`](docs/cli.md#dingtalk) | 启动钉钉通道 |
| [`feishu`](docs/cli.md#feishu) | 启动飞书通道 |
| [`desktop`](docs/cli.md#desktop) | 启动桌面通知 |
| [`webhook`](docs/cli.md#webhook) | 启动 Webhook 文字通道 |
| [`publish`](docs/cli.md#publish) | 写回：建分支、提交、推送并开 MR/PR |

## 配置示例

```toml
listen = "127.0.0.1:4780"

[agent]
name = "claude"
# {prompt} 换成提示词。续接会话的参数可以写在 resume_args，也可以在 command 里用 {session}。
# Claude Code：-p 非交互；--output-format json 让输出带 session_id 和最后回复 result；
# --resume {session} 续接，没有要续接的会话时，{session} 和它前面的 --resume 一起去掉；-- 之后是提示词。
# --allowedTools 列出允许的工具：能读文件、改文件、查 git 状态和差异、编译和跑测试；其他操作在非交互模式下会被拒绝。
command = ["claude", "-p", "--output-format", "json", "--allowedTools", "Read,Edit,Write,Glob,Grep,Bash(git status:*),Bash(git diff:*),Bash(git log:*),Bash(ls:*),Bash(cargo build:*),Bash(cargo test:*),Bash(cargo fmt:*)", "--resume", "{session}", "--", "{prompt}"]
# 从 agent 输出里读会话编号的前缀；为空表示不按前缀读。
# agent 输出是带 session_id 的 JSON（Claude Code 的 --output-format json）时，直接从 JSON 取会话编号和最后回复。
session_prefix = ""
resume_args = []

[[rules]]
name = "默认"
source = "*"
types = ["*"]
cwd = "/path/to/project"
prompt = ""
resume = true
parallel = true

# 定时规则：写了 cron 就只按时间触发，不再接事件。五段：分 时 日 月 周。
[[rules]]
name = "早报"
cron = "0 9 * * 1-5"
cwd = "/path/to/project"
prompt = "整理昨天的进展，写今天的安排。"

# 定时规则用的时区，不写时用本机时区。
# timezone = "Asia/Shanghai"

# 接 GitLab 或 GitHub。没有这一段就不轮询，publish 也会报错。
[forge]
provider = "gitlab"          # 或 "github"
repo = "group/project"       # GitHub 写 owner/name；GitLab 可以是 group/subgroup/project
# base_url = "https://git.example.com"   # 自建 GitLab 写实例地址；GitHub Enterprise 写 API 根地址，如 https://ghe.example.com/api/v3
# token_env = "GITLAB_TOKEN" # 访问令牌所在的环境变量，默认 GitLab 用 GITLAB_TOKEN，GitHub 用 GITHUB_TOKEN
# poll_secs = 60             # 中台每隔多少秒轮询一次；0 表示只允许 vibe-loop poll 手动轮询
# since_days = 30            # 只看最近多少天内更新过的；0 表示不限
# remote = "origin"          # 推送用的 git remote
# base_branch = "main"       # MR/PR 的目标分支；不写时读平台上的默认分支

# 接钉钉。没有这一段，vibe-loop dingtalk 会报错。
[dingtalk]
user_id = "manager001"            # 卡片私聊发给谁：这个人的员工 userId
card_template_id = "xxxx.schema"  # 卡片平台上发布的模板 ID
# robot_code = ""                 # 机器人编码；不写时用应用的 Client ID（企业内部应用的机器人编码就是 AppKey）
# client_id_env = "DINGTALK_CLIENT_ID"         # 应用 Client ID（原 AppKey）所在的环境变量
# client_secret_env = "DINGTALK_CLIENT_SECRET" # 应用 Client Secret（原 AppSecret）所在的环境变量
# answerers = ["manager001"]       # 允许在卡片上回答的人；不写时只有 user_id
# poll_secs = 3                    # 每隔多少秒向中台看一次新卡片和状态变化
# api_base = "https://api.dingtalk.com"
```

访问令牌不写进配置文件，从环境变量读。轮询只需要读权限；推送用本机 git 已有的凭据，开 MR/PR 用这个令牌（GitLab 需要 `api` 权限，GitHub 需要对 contents 和 pull requests 的写权限）。

## GitLab / GitHub

**轮询收事件。** 配置了 `[forge]` 后，中台每隔 `poll_secs` 秒列出仓库里的 issue 和 MR/PR（GitLab 读 issues、merge_requests；GitHub 读 issues、pulls，并去掉 issues 里混着的 PR）。每一项变成一条事件，经本机的 `POST /v1/events/<provider>` 送进内核，和 `vibe-loop emit` 走同一个入口，所以去重、同一事项合并、事件链层数限制都照常生效。

- 来源是 `gitlab` 或 `github`，规则里可以按 `source` 匹配。
- 事件类型是 `<类别>.<状态>`：`issue.open`、`issue.closed`、`merge_request.open`、`merge_request.merged`、`merge_request.closed`，GitHub 的合并请求叫 `pull_request.*`。
- 事件编号是 `仓库:类别:编号:最近更新时间`。没有变化时，再轮询得到同一个编号，被当作重复丢弃；有更新时更新时间变了，就是一条新事件。
- 对象（subject）是 `仓库#编号`，同一 issue 或 MR/PR 的事件归到同一事项。
- 第一次启动会把 `since_days` 天内更新过的 issue 和 MR/PR 都当作事件送入。

轮询看不到评论，也分不清一次更新具体是什么动作（打标签、改标题等）。Webhook 以后再做。

**最小写回。** `vibe-loop publish` 在 `--cwd`（默认当前目录）的仓库里：

1. 切到 `--branch`，不存在就新建；当前分支上未提交的改动会一起带过去。
2. 有未提交的改动（含新文件）就全部提交，提交说明默认用标题。
3. 推送到 `remote` 的这个分支，不强推。
4. 这个分支已经有开着的 MR/PR 就返回它，否则新建一个，目标分支是 `--base`、配置的 `base_branch` 或平台默认分支。

分支相对目标分支没有新提交时不开 MR/PR。执行进程跑完一轮后不会自动调用 publish，需要 agent 或人来执行。CI 检查和自动合并还没做。

## Claude Code

本机 Claude Code 2.1.332 实测：-p 非交互运行；--output-format json 的输出是一个 JSON 对象，session_id 是会话编号，result 是最后一条回复，is_error 为 true 表示出错。续接用 --resume <会话编号>，续接后 session_id 不变。执行进程认出这种 JSON 输出，不需要配 session_prefix。

非交互模式下，Claude Code 默认不能读工作目录以外的文件，也不能运行命令。所以每轮的资料（context.json）除了给出路径，也直接写进提示词。所以推荐配置用 --allowedTools 列出允许的工具（用户选定的做法，不用 --permission-mode acceptEdits，也不用 --dangerously-skip-permissions）。实测：不加时 Claude 改文件被拒绝，回执是“没跑成：写入权限被拒绝”；加上后能改文件，回执成功。列表以外的命令（例如 git commit、git push、npm）会被拒绝；项目用别的构建工具时，把对应的 Bash(...) 加进列表。续接会话时 --allowedTools 照样传给 Claude。

Codex 等其他命令行 agent 还没有对接验证。`examples/fake-agent.sh` 是验证内核用的本地假 agent，不是真的 AI。

## 钉钉通道

`vibe-loop dingtalk` 是单独的进程，和中台通过本机 HTTP 通信：

1. 连上 Stream 后，每隔 `poll_secs` 秒用 `GET /v1/cards/next` 取待送出的卡片，用“创建并投放卡片”接口（`POST /v1.0/card/instances/createAndDeliver`，`callbackType` 为 `STREAM`）以机器人私聊发给 `user_id`。卡片实例编号是 `vibe-loop-card-<卡片编号>`。已发出的卡片和同步到的版本记在数据目录的 `dingtalk-cards.json`，通道重启后不会重发。
2. 回答经 Stream 长连接推回来（topic `/v1.0/card/instances/callback`），通道调用 `POST /v1/cards/<卡片>/answer` 交给中台。不需要公网地址。
3. 只有卡片上的表单提交或按钮点击算回答。机器人收到的普通聊天消息（topic `/v1.0/im/bot/messages/get`）只确认收到，不算回答。`answerers` 以外的人提交也不算。
4. 卡片状态变了（已回答、已执行、已关闭，包括用 `vibe-loop answer` 在命令行回答的），通道用更新卡片接口（`PUT /v1.0/card/instances`）按同一个实例编号更新原卡片，隐藏表单、显示结果。

同一个回答重复到达时，中台发现卡片已经不是待回答状态，不会再开一轮。

**选项个数不固定的做法：列出编号选项，用单选提交。** 卡片上显示 `1. 选项一`、`2. 选项二`……，下面是表单：一个单选列表（选项同样带编号）和一个文字输入框，点提交。

依据（钉钉开放平台文档，没有在真实钉钉上验证）：

- [循环渲染](https://open.dingtalk.com/document/development/loop-rendering)和[使用循环渲染容器渲染列表](https://open.dingtalk.com/document/development/render-list-using-loop-rendering-containers)说明循环渲染容器能按对象数组显示个数不定的列表。但这两篇和[使用事件链实现卡片互动](https://open.dingtalk.com/document/development/using-event-chains-for-card-interaction)都没有说明循环里的按钮或容器点击后，回传请求能不能带上“点的是第几项”。所以没有采用“每个选项一个按钮”。
- [表单变量](https://open.dingtalk.com/document/development/form-variables)说明表单组件可以用 JSON 动态配置表单项，包括单选列表、下拉单选的可选项和文本输入；提交时触发回传请求，表单数据放在 `cardPrivateData.params.form` 里。单选列表的可选项由数据决定，个数可以变。

如果以后在真实钉钉上确认循环里的按钮能带回选项序号，可以改成每个选项一个按钮；通道已经能识别回传参数 `choice` 和按钮 id `option-<序号>`。

**卡片模板要定义的变量：**

| 变量 | 类型 | 内容 |
|---|---|---|
| `title` | 字符串 | 问题标题 |
| `text` | 字符串 | 说明，末尾附来源规则 |
| `options_text` | 字符串 | 带编号的选项，每行一个 |
| `options_md` | Markdown | 同上，Markdown 换行 |
| `form` | 表单 | 单选列表 `choice`（值为序号，从 1 开始）和多行文本 `answer`；没有选项时只有文本 |
| `is_open` | 布尔 | 待回答时为 true，用来控制表单是否显示 |
| `outcome` | 字符串 | 回答后的结果说明，待回答时为空 |

模板里放：标题、说明、选项列表；`is_open` 为 true 时显示表单组件（绑定 `form`）；否则显示 `outcome`。

**在钉钉开放平台准备：**

1. 建一个企业内部应用，添加机器人能力，消息接收模式选 Stream 模式，发布应用。
2. 申请“互动卡片实例写权限”（Card.Instance.Write）。
3. 在卡片平台按上表建模板并发布，记下模板 ID。
4. 拿到应用的 Client ID 和 Client Secret，放进环境变量 `DINGTALK_CLIENT_ID`、`DINGTALK_CLIENT_SECRET`，不要写进配置文件。
5. 查到接收人的员工 userId，写进 `dingtalk.user_id`。接收人要能收到这个机器人的私聊。

启动顺序：`vibe-loop hub`、`vibe-loop worker`、`vibe-loop dingtalk`。

`examples/fake-dingtalk.py` 是验证用的本地假钉钉，模拟发卡片、Stream 推送和更新卡片，不是真的钉钉。

## 定时规则

规则里写 cron（五段：分 时 日 月 周，支持 *、a-b、a,b、*/n、a-b/n；0 和 7 都是周日），这条规则就只按时间触发，不再接事件。到点时记一条来源 schedule、类型 schedule.tick 的事件，派给这条规则，和其他事件一样排队、合并、执行。

- 时区用 timezone，不写时用本机时区。
- 规则第一次出现（或 cron 改了）时只记下下一次到点，不补过去的。
- 中台停了一阵，期间错过多次，再起来只补最近一次。
- 下一次到点记在日志里，重启后接着算，同一个到点不会触发两次。
- cron 或时区写错、定时永远不会到来、定时规则重名时，中台启动时报错退出。
- vibe-loop status 会列出每条定时规则的下次到点。

做法参照 agent-autoloop 的定时规则。

## 执行进程并发

worker_concurrency 是一个执行进程同时跑几轮，默认 1。同一规则的同一事项不会同时跑两轮；不同事项可以同时跑。

## 回执格式

agent 最后一条消息的第一行是结论：

- `完成：...`
- `没事可做：...`
- `没跑成：...` 或 `失败：...`
- `取消：...`
- `待你处理：...`（配合回执里的 ask）

需要人决定、约复查、发新事件时，末尾附：

    ```vibe-loop
    {"ask":[{"title":"...","text":"...","options":["A","B"],"about":"...","key":"..."}],
     "notice":[{"title":"...","text":"..."}],
     "later":[{"key":"...","at":"2026-12-15T09:00:00+08:00","about":"..."}],
     "events":[{"id":"...","type":"...","subject":"..."}]}
    ```

回执 JSON 写错时，如果 agent 支持续接会话，执行进程在原会话里只让它重写最后一条消息，最多两次。续接参数写在 resume_args 里，或者 command 里用了 {session}（推荐的 Claude 配置就是这样），都算支持续接。仍读不懂就保留结论、丢弃回执，并记一张通知卡片。

## 默认规则（沿用参照工程）

- 失败后 5 分钟再派，间隔每次翻倍，最长 1 小时。
- 第 3 次失败记一张通知卡片。
- 连续失败 10 次取消这一轮，并记通知卡片。
- 事件链超过 8 层只记录，不再派发。
- 同一来源、同一事件编号只记一次。
- 同一事项已有一轮排队时，新事件并进那一轮。
- 已领取的一轮超过 `lease_secs`（默认 300 秒）没有心跳，按中断处理，进入重试。

## HTTP 接口

- `POST /v1/events/<来源>`：事件入口。以后的轮询和 Webhook 都走这里。
- `GET /v1/work?claim=<编号>&wait=<秒>`：执行进程领活。
- `POST /v1/runs/<轮次>/heartbeat`：报告还在跑。
- `POST /v1/runs/<轮次>/result`：交回执。同一个令牌重复提交同样内容，返回同样结果。
- `POST /v1/runs/<轮次>/stop`：停止一轮。
- `POST /v1/cards/<卡片>/answer`：回答问题。以后的钉钉通道也走这里。
- `GET /v1/cards/next`：通用通道接口，返回待送出的卡片。
- `GET /v1/state`、`GET /v1/verify`

## 还没做

- 钉钉通道已实现（模板互动卡片 + Stream 回调），只用本地假钉钉验证过，没有在真实钉钉上验证，卡片模板也还没有在卡片平台上实际搭建。
- GitLab / GitHub 的 Webhook、评论事件、CI 检查和自动合并。轮询收事件和最小写回已实现，只用本地假 forge 验证过，没有用真实账号验证。
- 执行进程跑完后自动写回。
- 定时规则和执行进程并发已实现。
- Codex 等其他命令行 agent 的对接验证。
- 暂停规则、用量统计。
