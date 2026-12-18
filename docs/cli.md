# CLI 参考

`vibe-loop` 的子命令说明。用法以当前二进制为准，也可用 `vibe-loop <命令> --help` 查看。

全局选项：`-h` / `--help`、`-V` / `--version`。

---

## 启动与进程

### init

写一份默认配置到数据目录（已有配置时不覆盖）。数据目录默认 `~/.vibe-loop/`，可用 `VIBE_LOOP_HOME` 改。

```
vibe-loop init
```

无参数。

### hub

启动中台进程：监听 HTTP（默认 `127.0.0.1:4780`），保存状态，对外提供事件与领活接口。

```
vibe-loop hub
```

示例：

```bash
vibe-loop hub
```

### worker

启动执行进程：向中台领活，子进程启动 agent，定期心跳，把回执交回中台。

```
vibe-loop worker
```

示例：

```bash
vibe-loop worker
```

---

## 事件与轮次

### emit

送一条事件进中台。与 HTTP `POST /v1/events/<来源>` 同一入口。

```
vibe-loop emit --id <ID> [OPTIONS]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `--id <ID>` | 事件编号（必填） | — |
| `--source <SOURCE>` | 来源 | `local` |
| `--type <KIND>` | 事件类型 | `manual` |
| `--subject <SUBJECT>` | 对象（同一事项合并用） | 空 |
| `--summary <SUMMARY>` | 摘要 | 空 |
| `--detail <DETAIL>` | 详情 | 空 |
| `--dry-run` | 只预演：按配置看会交给哪些规则，不送进中台 | 关 |

示例：

```bash
vibe-loop emit --id fix-42 --type issue.open --subject "group/project#42" --summary "登录超时"
```

### run

立即让一条规则跑一轮，照常排队派活。

```
vibe-loop run <RULE> [OPTIONS]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `<RULE>` | 规则名 | — |
| `--subject <SUBJECT>` | 对象 | 空 |
| `--reason <REASON>` | 原因说明 | 空 |

### stop

停止一轮。

```
vibe-loop stop <RUN>
```

| 参数 | 说明 |
|---|---|
| `<RUN>` | 轮次编号 |

### poll

轮询一次 GitLab / GitHub，把 issue 和 MR/PR 作为事件送进中台。需要配置 `[forge]`。

```
vibe-loop poll
```

无参数。

---

## 卡片与规则控制

### answer

回答一个待决定的问题：选项序号从 1 开始；也可以 `--text` 写自由回答。

```
vibe-loop answer <CARD> [CHOICE] [--text <TEXT>]
```

| 参数 | 说明 |
|---|---|
| `<CARD>` | 卡片编号 |
| `[CHOICE]` | 选项序号（从 1 开始） |
| `--text <TEXT>` | 文字回答 |

示例：

```bash
vibe-loop answer 7 2
vibe-loop answer 7 --text "先修超时再优化"
```

### resolve

把一张还开着的卡片结案，写下结果（不是「回答选项」，而是关闭并记录结局）。

```
vibe-loop resolve <CARD> <RESULT>...
```

| 参数 | 说明 |
|---|---|
| `<CARD>` | 卡片编号 |
| `<RESULT>...` | 结案结果（可多词，必填） |

### pause

暂停一条规则：暂停期间到点不跑、来事件不接也不排队，直到恢复或到 `--until`。

```
vibe-loop pause <RULE> [--reason <REASON>] [--until <UNTIL>]
```

| 参数 | 说明 |
|---|---|
| `<RULE>` | 规则名 |
| `--reason <REASON>` | 暂停原因 |
| `--until <UNTIL>` | 到这个时间自动恢复，带时区，例如 `2026-12-16T09:00:00+08:00` |

示例：

```bash
vibe-loop pause 默认 --reason "发版窗口" --until 2026-12-16T09:00:00+08:00
```

### resume

恢复一条规则，并列出暂停期间跳过的事件。

```
vibe-loop resume <RULE>
```

| 参数 | 说明 |
|---|---|
| `<RULE>` | 规则名 |

### replay

补跑这条规则从这个时间起暂停时跳过的事件，每条只补一次。

```
vibe-loop replay <RULE> --since <SINCE>
```

| 参数 | 说明 |
|---|---|
| `<RULE>` | 规则名 |
| `--since <SINCE>` | 起始时间（必填） |

---

## 观测与排查

### status

看事件、轮次、待回答问题和复查。

```
vibe-loop status [--json]
```

| 参数 | 说明 |
|---|---|
| `--json` | JSON 输出 |

示例：

```bash
vibe-loop status
vibe-loop status --json
```

### wakeups

按规则和叫醒原因（到期复查、人工回答、其他触发）分组，看最近做完的轮次和用量。

```
vibe-loop wakeups [RULE] [--limit <LIMIT>] [--json]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `[RULE]` | 只看一条规则 | 全部 |
| `--limit <LIMIT>` | 最多看多少轮历史 | `100` |
| `--json` | JSON 输出 | 关 |

### runs

分页列出做完的轮次，新的在前。

```
vibe-loop runs [RULE] [--before <BEFORE>] [--limit <LIMIT>] [--json]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `[RULE]` | 只看一条规则 | 全部 |
| `--before <BEFORE>` | 只看这个编号之前的轮次 | — |
| `--limit <LIMIT>` | 每页多少轮 | `20` |
| `--json` | JSON 输出 | 关 |

### why

看某一轮的来龙去脉。

```
vibe-loop why <RUN> [--json]
```

| 参数 | 说明 |
|---|---|
| `<RUN>` | 轮次编号 |
| `--json` | JSON 输出 |

示例：

```bash
vibe-loop why 42
```

### verify

核对：从日志重算的状态是否和当前状态一致。

```
vibe-loop verify
```

无参数。

---

## 配置

### check

检查配置：格式、定时规则、规则名和规则组。

```
vibe-loop check [FILE]
```

| 参数 | 说明 |
|---|---|
| `[FILE]` | 要检查的配置文件；不写就用数据目录里的 `config.toml` |

示例：

```bash
vibe-loop check
vibe-loop check ./config.toml
```

### rules

解释配置：列出规则、Agent 和它们的设置。

```
vibe-loop rules <ACTION> [FILE]
```

| 参数 | 说明 |
|---|---|
| `<ACTION>` | 目前为 `explain` |
| `[FILE]` | 配置文件；不写就用数据目录里的 `config.toml` |

```bash
vibe-loop rules explain
```

---

## 通道与写回

### dingtalk

启动钉钉通道：发卡片、收 Stream 回调。需要配置 `[dingtalk]`。

```
vibe-loop dingtalk
```

示例：

```bash
vibe-loop dingtalk
```

### feishu

启动飞书通道：把卡片私聊发出去，状态变化时更新。

```
vibe-loop feishu
```

### desktop

启动桌面通知：有新卡片时在本机弹通知，只提醒，不能在通知上回答。

```
vibe-loop desktop
```

### webhook

启动只发文字的 Webhook 通道：钉钉、企微群机器人，Slack、Discord Webhook。

```
vibe-loop webhook [NAME]
```

| 参数 | 说明 |
|---|---|
| `[NAME]` | 只启动这个名字的 Webhook；不写就全部启动 |

### publish

写回：建分支、提交当前改动、推送，并开 MR 或 PR。需要配置 `[forge]`。

```
vibe-loop publish --branch <BRANCH> --title <TITLE> [OPTIONS]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `--branch <BRANCH>` | 分支名（必填） | — |
| `--title <TITLE>` | MR / PR 标题（必填） | — |
| `--message <MESSAGE>` | 提交说明 | 用标题 |
| `--body <BODY>` | MR / PR 说明 | 空 |
| `--base <BASE>` | 目标分支 | 配置或平台默认分支 |
| `--cwd <CWD>` | 本地仓库目录 | `.` |

示例：

```bash
vibe-loop publish --branch vibe/fix-login --title "修复登录超时" --cwd /path/to/project
```
