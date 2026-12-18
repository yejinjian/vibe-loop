//! 跨模块/模块级命名常量的集中处。按来源域分段，改值时先看注释里的单位与约束。

// ---------- kernel ----------

/// 一分钟的毫秒数；内核里用毫秒时间戳做间隔判断。
pub(crate) const MINUTE: i64 = 60_000;

/// 暂停原因/说明的最大字数（按 Unicode 字符计）。
pub(crate) const PAUSE_REASON: usize = 500;

/// 限时相关操作允许的最长跨度：7 天（毫秒）。
pub(crate) const LIMIT_LONGEST: i64 = 7 * 24 * 60 * MINUTE;

/// Worker 离线告警卡片的 key 前缀。
pub(crate) const OFFLINE_PREFIX: &str = "worker:offline:";

// ---------- dingtalk ----------

/// 钉钉 Stream：互动卡片回调 topic。
pub(crate) const CARD_CALLBACK_TOPIC: &str = "/v1.0/card/instances/callback";

/// 钉钉 Stream：机器人单聊消息 topic。
pub(crate) const BOT_MESSAGE_TOPIC: &str = "/v1.0/im/bot/messages/get";

// ---------- cron ----------

/// 往后最多搜索的天数；覆盖一个闰日周期仍找不到则视为永不触发。
pub(crate) const HORIZON: u32 = 8 * 366;

// ---------- receipt ----------

/// Markdown 代码围栏标记，用于拼提示词里的代码块。
pub(crate) const MARKDOWN_FENCE: &str = "```";
