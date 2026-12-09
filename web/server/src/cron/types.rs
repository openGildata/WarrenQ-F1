//! 定时任务类型：对 `E:\release code\ai-data-agent\src\cron\types.ts` 的 Rust 镜像。
//!
//! 旧项目能力小结（本执行器覆盖范围）：
//! - 3 种调度：`at`（单次绝对时间）/ `every`（固定间隔）/ `cron`（5 字段表达式，
//!   另支持首段为 `0` 的 6 字段写法做兼容）；叠加 `mode`（regular/monitor）、
//!   `tradingDayOnly`（主判 WarrenQ 日历、不可用时兜底双休日）、`market`（CN_A/US/HK，缺省 CN_A）、
//!   `activeHours`（监控时段闸门）。
//! - 2 种载荷：`systemEvent`（主会话注入纯文本）/ `agentTurn`（隔离 agent 跑一句话，
//!   带 `model/thinking/timeoutSeconds/toolsAllow/lightContext`）。
//! - 4 种会话目标：`main` / `isolated` / `current` / `session:<threadId>`。
//! - 3 种投递：`none` / `announce`（本期仅记运行日志，无外部通道）/ `webhook`（HTTP POST）。
//!
//! codex 适配扩展（旧项目没有）：`CronJob.cwd`——上游 `thread/start` 需要工作目录，
//! 缺省时执行器建线程不带 `cwd`（由 app-server 侧默认），建议创建任务时显式传。

use serde::{Deserialize, Serialize};

/// 调度体。`kind` 标签与旧项目 `CronSchedule.kind` 一致。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Schedule {
    /// 单次：`at` 为绝对时间（RFC3339 / `YYYY-MM-DD HH:MM:SS` / epoch 毫秒）。
    #[serde(rename_all = "camelCase")]
    At {
        at: String,
        #[serde(default)]
        mode: MonitorMode,
        #[serde(default)]
        trading_day_only: bool,
        #[serde(default)]
        market: Option<TradingMarket>,
        #[serde(default)]
        active_hours: Option<ActiveHours>,
    },
    /// 间隔：`everyMs` 毫秒；`anchorMs` 缺省=创建时间。
    #[serde(rename_all = "camelCase")]
    Every {
        every_ms: i64,
        #[serde(default)]
        anchor_ms: Option<i64>,
        #[serde(default)]
        weekdays: Option<Vec<u8>>,
        #[serde(default)]
        mode: MonitorMode,
        #[serde(default)]
        trading_day_only: bool,
        #[serde(default)]
        market: Option<TradingMarket>,
        #[serde(default)]
        active_hours: Option<ActiveHours>,
    },
    /// 表达式：5 字段 `分 时 日 月 周`（另兼容首段为 `0` 的 6 字段）。
    #[serde(rename_all = "camelCase")]
    Cron {
        expr: String,
        #[serde(default)]
        tz: Option<String>,
        #[serde(default)]
        stagger_ms: Option<i64>,
        #[serde(default)]
        mode: MonitorMode,
        #[serde(default)]
        trading_day_only: bool,
        #[serde(default)]
        market: Option<TradingMarket>,
        #[serde(default)]
        active_hours: Option<ActiveHours>,
    },
}

impl Schedule {
    pub fn is_monitor(&self) -> bool {
        matches!(
            self,
            Self::At {
                mode: MonitorMode::Monitor,
                ..
            } | Self::Every {
                mode: MonitorMode::Monitor,
                ..
            } | Self::Cron {
                mode: MonitorMode::Monitor,
                ..
            }
        )
    }

    pub fn trading_day_only(&self) -> bool {
        match self {
            Schedule::At {
                trading_day_only, ..
            }
            | Schedule::Every {
                trading_day_only, ..
            }
            | Schedule::Cron {
                trading_day_only, ..
            } => *trading_day_only,
        }
    }

    pub fn active_hours(&self) -> Option<&ActiveHours> {
        match self {
            Schedule::At { active_hours, .. }
            | Schedule::Every { active_hours, .. }
            | Schedule::Cron { active_hours, .. } => active_hours.as_ref(),
        }
    }

    pub fn market(&self) -> TradingMarket {
        match self {
            Schedule::At { market, .. }
            | Schedule::Every { market, .. }
            | Schedule::Cron { market, .. } => market.unwrap_or_default(),
        }
    }
}

/// 交易市场（旧项目 `TradingMarket`）：缺省 CN_A。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TradingMarket {
    #[default]
    #[serde(rename = "CN_A")]
    CnA,
    #[serde(rename = "US")]
    Us,
    #[serde(rename = "HK")]
    Hk,
}

impl TradingMarket {
    pub fn as_str(&self) -> &'static str {
        match self {
            TradingMarket::CnA => "CN_A",
            TradingMarket::Us => "US",
            TradingMarket::Hk => "HK",
        }
    }
}

/// 旧项目 `schedule.mode`：`regular` 到点必执行，`monitor` 按间隔检测（未触发静默）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MonitorMode {
    #[default]
    Regular,
    Monitor,
}

/// 监控时段（旧项目 `activeHours`）：区间外不拉起执行，`nextRunAtMs` 指向窗口内下一槽。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveHours {
    /// 窗口开始 `HH:mm`（闭区间首槽）。
    pub start: String,
    /// 窗口结束 `HH:mm`（闭区间末槽；本期禁跨日）。
    pub end: String,
    /// IANA 时区，默认 `Asia/Shanghai`。
    #[serde(default)]
    pub timezone: Option<String>,
}

/// 会话目标（旧项目 `CronSessionTarget`）。
/// `session:<threadId>` 指向已存在的上游 thread。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionTarget {
    Main,
    #[default]
    Isolated,
    Current,
    Session(String),
}

impl Serialize for SessionTarget {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            SessionTarget::Main => s.serialize_str("main"),
            SessionTarget::Isolated => s.serialize_str("isolated"),
            SessionTarget::Current => s.serialize_str("current"),
            SessionTarget::Session(id) => s.serialize_str(&format!("session:{id}")),
        }
    }
}

impl<'de> Deserialize<'de> for SessionTarget {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        let v = raw.trim();
        match v {
            "main" => Ok(SessionTarget::Main),
            "isolated" => Ok(SessionTarget::Isolated),
            "current" => Ok(SessionTarget::Current),
            _ if v.starts_with("session:") => {
                let id = v["session:".len()..].trim();
                if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains('\0') {
                    return Err(serde::de::Error::custom(
                        "invalid cron sessionTarget session id",
                    ));
                }
                Ok(SessionTarget::Session(id.to_string()))
            }
            _ => Err(serde::de::Error::custom(
                "sessionTarget must be main|isolated|current|session:<id>",
            )),
        }
    }
}

/// 唤醒模式（旧项目 `CronWakeMode`）：`main` 目标 + `systemEvent` 时生效。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WakeMode {
    /// 注入后等待主链空闲即跑一轮。
    #[default]
    Now,
    /// 只注入，等下一次心跳。
    NextHeartbeat,
}

/// 任务载荷（旧项目 `CronPayload`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Payload {
    /// 主会话注入：`main` 目标专用。
    SystemEvent { text: String },
    /// 隔离 agent 跑一句话：`isolated/current/session:*` 目标专用。
    #[serde(rename_all = "camelCase")]
    AgentTurn {
        message: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        thinking: Option<String>,
        #[serde(default)]
        timeout_seconds: Option<f64>,
        #[serde(default)]
        tools_allow: Option<Vec<String>>,
        #[serde(default)]
        light_context: Option<bool>,
    },
}

/// 投递模式（旧项目 `CronDeliveryMode`）。
///
/// `Unknown` 必须保留并带 `#[serde(other)]`：手写/旧版本写入的未知值（例如
/// `mode:"email"`）若让整条反序列化失败，会让整个 `web-cron.json` 解析失败，
/// 随后任一写操作把空表覆盖回盘 → 全部定时任务永久丢失。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryMode {
    #[default]
    None,
    Announce,
    Webhook,
    Feishu,
    Wecom,
    Weixin,
    /// 未知/不支持的取值（容错占位，不参与投递）。
    #[serde(other)]
    Unknown,
}

/// 单个投递目标（旧项目 `CronDeliveryTarget`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryTarget {
    pub channel: String,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

/// 投递配置（旧项目 `CronDelivery` 子集）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    #[serde(default)]
    pub mode: DeliveryMode,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub targets: Option<Vec<DeliveryTarget>>,
}

/// 失败告警（旧项目 `CronFailureAlert` 子集：连续失败 N 次后往 webhook 目标推一次）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureAlert {
    #[serde(default)]
    pub after: Option<u32>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub cooldown_ms: Option<i64>,
}

/// 运行状态（旧项目 `CronRunStatus`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    #[default]
    Ok,
    Error,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunTrigger {
    Scheduled,
    Test,
    Manual,
}

impl RunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Test => "test",
            Self::Manual => "manual",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MonitorStatus {
    Hit,
    Miss,
    Unknown,
}

/// 投递结果（旧项目 `CronDeliveryStatus` 子集）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Delivered,
    NotDelivered,
    Partial,
    #[default]
    NotRequested,
    Unknown,
}

/// 任务持久态（旧项目 `CronJobState` 子集）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobState {
    /// 上游为该任务自动分配的会话。显式 `session:<id>` 仍由 sessionTarget 指定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub next_run_at_ms: Option<i64>,
    #[serde(default)]
    pub running_at_ms: Option<i64>,
    #[serde(default)]
    pub last_run_at_ms: Option<i64>,
    #[serde(default)]
    pub last_run_status: Option<RunStatus>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_duration_ms: Option<i64>,
    #[serde(default)]
    pub consecutive_errors: u32,
    #[serde(default)]
    pub last_delivery_status: DeliveryStatus,
    #[serde(default)]
    pub last_delivery_error: Option<String>,
    #[serde(default)]
    pub last_delivered: bool,
}

/// 定时任务本体（旧项目 `CronJob` 的 codex 适配版）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJob {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub delete_after_run: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub schedule: Schedule,
    #[serde(default)]
    pub session_target: SessionTarget,
    #[serde(default)]
    pub wake_mode: WakeMode,
    pub payload: Payload,
    #[serde(default)]
    pub delivery: Option<Delivery>,
    #[serde(default)]
    pub failure_alert: Option<FailureAlert>,
    #[serde(default)]
    pub valid_from: Option<String>,
    #[serde(default)]
    pub valid_to: Option<String>,
    /// codex 适配：`thread/start` 用工作目录（缺省由 app-server 默认）。
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub state: JobState,
}

/// 创建请求（`id/createdAtMs/updatedAtMs/state` 由服务端生成）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateJob {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub delete_after_run: bool,
    pub schedule: Schedule,
    #[serde(default)]
    pub session_target: SessionTarget,
    #[serde(default)]
    pub wake_mode: WakeMode,
    pub payload: Payload,
    #[serde(default)]
    pub delivery: Option<Delivery>,
    #[serde(default)]
    pub failure_alert: Option<FailureAlert>,
    #[serde(default)]
    pub valid_from: Option<String>,
    #[serde(default)]
    pub valid_to: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// 更新补丁（全字段可选）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateJob {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub delete_after_run: Option<bool>,
    #[serde(default)]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub session_target: Option<SessionTarget>,
    #[serde(default)]
    pub wake_mode: Option<WakeMode>,
    #[serde(default)]
    pub payload: Option<Payload>,
    #[serde(default)]
    pub delivery: Option<Option<Delivery>>,
    #[serde(default)]
    pub failure_alert: Option<Option<FailureAlert>>,
    #[serde(default)]
    pub valid_from: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub valid_to: Option<Option<String>>,
    #[serde(default)]
    pub cwd: Option<Option<String>>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// 单轮运行日志。产物按会话轮次读取，日志只记录关联信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLogEntry {
    pub job_id: String,
    pub job_name: String,
    pub run_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<RunTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_status: Option<MonitorStatus>,
    pub status: RunStatus,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub delivered: bool,
    #[serde(default)]
    pub delivery_status: DeliveryStatus,
    #[serde(default)]
    pub delivery_error: Option<String>,
    #[serde(default)]
    pub output_text: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// 执行器单轮产出（内存态，落盘前转成 `RunLogEntry` + `JobState` 更新）。
#[derive(Debug, Clone, Default)]
pub struct ExecutionOutcome {
    pub status: RunStatus,
    pub monitor_status: Option<MonitorStatus>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub output_text: Option<String>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub cwd: Option<String>,
    pub delivered: bool,
    pub delivery_status: DeliveryStatus,
    pub delivery_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_job_distinguishes_missing_and_cleared_valid_to() -> Result<(), serde_json::Error> {
        let untouched: UpdateJob = serde_json::from_str("{}")?;
        let cleared: UpdateJob = serde_json::from_str(r#"{"validTo":null}"#)?;
        let changed: UpdateJob = serde_json::from_str(r#"{"validTo":"2026-12-01"}"#)?;
        assert_eq!(untouched.valid_to, None);
        assert_eq!(cleared.valid_to, Some(None));
        assert_eq!(changed.valid_to, Some(Some("2026-12-01".to_string())));
        Ok(())
    }

    fn from_str<T: serde::de::DeserializeOwned>(s: &str) -> T {
        match serde_json::from_str(s) {
            Ok(v) => v,
            Err(e) => panic!("json parse failed: {e}"),
        }
    }

    fn check(ok: bool, msg: &str) {
        if !ok {
            panic!("assertion failed: {msg}");
        }
    }

    #[test]
    fn session_target_round_trip() {
        let t: SessionTarget = from_str("\"session:abc123\"");
        assert_eq!(t, SessionTarget::Session("abc123".to_string()));
        assert_eq!(
            serde_json::to_string(&SessionTarget::Main)
                .unwrap_or_else(|e| panic!("json stringify failed: {e}")),
            "\"main\""
        );
        assert!(serde_json::from_str::<SessionTarget>("\"nope\"").is_err());
    }

    #[test]
    fn payload_tag_shape_matches_legacy() {
        let p: Payload = from_str(r#"{"kind":"agentTurn","message":"hi"}"#);
        assert!(matches!(p, Payload::AgentTurn { .. }));
        let p2: Payload = from_str(r#"{"kind":"systemEvent","text":"hi"}"#);
        assert!(matches!(p2, Payload::SystemEvent { .. }));
    }

    #[test]
    fn schedule_every_camel_case_fields() {
        let s: Schedule = from_str(
            r#"{"kind":"every","everyMs":60000,"anchorMs":1000000,"tradingDayOnly":true}"#,
        );
        match s {
            Schedule::Every {
                every_ms,
                anchor_ms,
                trading_day_only,
                ..
            } => {
                check(every_ms == 60_000, "every_ms");
                check(anchor_ms == Some(1_000_000), "anchor_ms");
                check(trading_day_only, "trading_day_only");
            }
            _ => panic!("wrong variant"),
        }
        let p: Payload = from_str(
            r#"{"kind":"agentTurn","message":"hi","timeoutSeconds":30,"lightContext":true}"#,
        );
        match p {
            Payload::AgentTurn {
                timeout_seconds,
                light_context,
                ..
            } => {
                check(timeout_seconds == Some(30.0), "timeout_seconds");
                check(light_context == Some(true), "light_context");
            }
            _ => panic!("wrong payload"),
        }
    }
}
