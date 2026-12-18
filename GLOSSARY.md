# vibe-loop

运维管理 AI 做 vibe-coding 的事件驱动 agent-loop 中台。

## Language

**管理台**：
面向运维人员的只读运维界面，以单页仪表盘呈现中台当前状态（事件、轮次、卡片、复查等），不发起写操作。
_Avoid_：控制台后台, Admin UI, Dashboard（泛称）

**复查**：
按约定时间再次叫醒某一规则与事项的定时器（内核中的 timer），用于延后跟进而非即时人工回答。
_Avoid_：later, timer（对外口头可混用，文档优先用复查）
