// 创建/编辑表单（React 重写，对标源 chat-standalone/cron-create.ts 的分节结构）。
// cadence 模型与源一致（常规：单次/每小时/每天/每周/每月/自定义；监控：分钟/小时），
// 映射到本项目后端 schedule（at/every/cron）。ui-date-picker 等 lit 组件用原生
// input[type=date/time/number] 代替；推送走 5 渠道网格 + announce/targets 真通道
// （对标源 cron-push.ts）；微信 30min 下限全链路钳制。
import { useEffect, useMemo, useRef, useState } from "react";
import { listWorkspaces } from "../../../api/workspaces";
import type { Workspace } from "../../../api/types";
import { fetchModels } from "../../../api/xiaoq";
import { useComposerSkills } from "../../../features/composer/useComposerSkills";
import { CronPromptEditor, type CronPromptEditorHandle } from "./CronPromptEditor";
import wecomPushImg from "../../../assets/cron/push-channels/wecom.png";
import weixinPushImg from "../../../assets/cron/push-channels/weixin.png";
import feishuPushImg from "../../../assets/cron/push-channels/feishu.png";
import dingtalkPushImg from "../../../assets/cron/push-channels/dingtalk.png";
import emailPushImg from "../../../assets/cron/push-channels/email.svg";
import type { CreateCronJob, CronJob } from "../../../entities/cron/types";
import { DropdownSelect, type DropdownSelectChangeDetail } from "../../../shared/ui-kit/DropdownSelect";
import {
  fetchChannelStatus,
  fetchDingtalkAccounts,
  fetchEmailBinding,
  fetchFeishuAccounts,
  fetchWecomAccounts,
  fetchWeixinAccounts,
} from "../../../entities/channel/api";

/** 模型下拉图标底（对齐 Composer MODEL_ICON_BG，渐变首字色块）。 */
const MODEL_ICON_BG = "linear-gradient(-45deg, #0080ff 0%, #c955ff 100%)";

/** 技能触发图标（对齐 Composer SkillIcon，DropdownSelect 专用 node 图标）。 */
function SkillTriggerIcon(): React.JSX.Element {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        d="M7.20005 9.85828L4.99627 13.7805C4.56163 14.554 3.54803 14.7727 2.83311 14.2472C2.15922 13.7519 2.03047 12.7964 2.5492 12.1404L7.2 6.25828"
        stroke="#1E1F1F"
        strokeWidth="1.2"
        strokeLinecap="round"
      />
      <path
        d="M5.12095 2.05812C5.59434 1.41411 6.46819 1.22257 7.13835 1.65816C8.05433 2.25352 9.37589 3.19396 10.6564 4.39609C12.4936 6.12081 13.8419 8.08689 14.3027 8.796C14.4097 8.96071 14.3998 9.17205 14.2834 9.33033C14.1389 9.52702 13.8721 9.58651 13.6586 9.46819C12.768 8.97466 10.4688 7.70062 8.87609 6.81807C7.88829 6.27071 6.52154 5.71856 5.38563 5.29813C4.35792 4.91775 3.94999 3.65113 4.59903 2.76816L5.12095 2.05812Z"
        stroke="#1E1F1F"
        strokeWidth="1.2"
      />
      <path
        d="M13.1413 11.7689L12.0187 11.3947L11.6444 10.272C11.5227 9.90933 10.9227 9.90933 10.8009 10.272L10.4267 11.3947L9.304 11.7689C9.12267 11.8293 9 11.9991 9 12.1902C9 12.3813 9.12267 12.5511 9.304 12.6116L10.4267 12.9858L10.8009 14.1084C10.8613 14.2898 11.032 14.4124 11.2231 14.4124C11.4142 14.4124 11.584 14.2898 11.6453 14.1084L12.0196 12.9858L13.1422 12.6116C13.3236 12.5511 13.4462 12.3813 13.4462 12.1902C13.4462 11.9991 13.3236 11.8293 13.1422 11.7689H13.1413Z"
        fill="#1C1F21"
      />
    </svg>
  );
}

export type RegularCadence = "once" | "hourly" | "daily" | "weekly" | "monthly" | "custom";

/** 推送渠道（对标源 cron-push.ts PUSH_CHANNEL_OPTIONS，顺序对齐 Figma）。 */
export interface PushChannelOption {
  id: string;
  label: string;
}

export const PUSH_CHANNEL_OPTIONS: PushChannelOption[] = [
  { id: "wecom", label: "企业微信" },
  { id: "weixin", label: "微信" },
  { id: "feishu", label: "飞书" },
  { id: "dingtalk", label: "钉钉" },
  { id: "email", label: "邮箱" },
];

/** 推送渠道真实图标（对标源 PUSH_CHANNEL_ICONS，直接复用源 push-channels 资产）。 */
export const PUSH_CHANNEL_ICONS: Record<string, string> = {
  wecom: wecomPushImg,
  weixin: weixinPushImg,
  feishu: feishuPushImg,
  dingtalk: dingtalkPushImg,
  email: emailPushImg,
};

/** 微信推送渠道 id（本仓库后端规范用 weixin；兼容源 openclaw-weixin 读入时归一）。 */
export const WEIXIN_PUSH_CHANNEL_ID = "weixin";
/** 源渠道 id（仅读入归一用，不对外展示）。 */
const LEGACY_WEIXIN_PUSH_CHANNEL_ID = "openclaw-weixin";

/** 微信渠道推送间隔下限（分钟）：受微信平台限制，单个监控任务最低每 30 分钟一次。 */
export const WEIXIN_MIN_MONITOR_INTERVAL_MINUTES = 30;

/** 渠道 id 归一：源 openclaw-weixin/别名统一到本仓库 weixin/wecom/feishu。 */
export function normalizePushChannelId(raw: string): string {
  const v = (raw ?? "").trim().toLowerCase();
  if (v === LEGACY_WEIXIN_PUSH_CHANNEL_ID || v === "wechat" || v === "wx") return "weixin";
  if (v === "qywx" || v === "wecom-app" || v === "wecom_app") return "wecom";
  if (v === "lark") return "feishu";
  if (v === "ding" || v === "dd") return "dingtalk";
  return v;
}

/** 微信开启时监控间隔下限（分钟；按小时单位天然满足，不受控）。 */
export function resolveMonitorIntervalMin(form: { pushChannels: string[]; monitorCadence: "byMinute" | "byHour" }): number {
  const weixinEnabled = form.pushChannels.map(normalizePushChannelId).includes(WEIXIN_PUSH_CHANNEL_ID);
  if (weixinEnabled && form.monitorCadence === "byMinute") return WEIXIN_MIN_MONITOR_INTERVAL_MINUTES;
  return 1;
}

/** 开启微信渠道时，低于 30 分钟下限的监控间隔同步抬升（仅 byMinute 场景）。 */
export function clampMonitorIntervalForWeixin(form: {
  pushChannels: string[];
  monitorCadence: "byMinute" | "byHour";
  monitorInterval: number;
}): number {
  return Math.max(resolveMonitorIntervalMin(form), form.monitorInterval);
}

/** 需要用户显式填目标才能投递的渠道（后端没有可用的默认收件人）。 */
export const PUSH_TARGET_REQUIRED_CHANNELS: Record<string, { placeholder: string; hint: string }> = {
  dingtalk: {
    placeholder: "user:<userId> 或 group:<openConversationId>",
    hint: "钉钉必须填目标：留空会退回该账号「最近一次会话」，新配账号在有人发过消息前投递必失败。",
  },
  email: {
    placeholder: "收件邮箱，如 you@example.com",
    hint: "留空则投递到「个人中心 → 邮箱集成」里已验证的收件邮箱。",
  },
};

/** 表单开关状态 → 后端 delivery（对标源 buildDeliveryFromPushChannels；weixin 直写后端规范）。 */
export function buildDeliveryFromPushChannels(
  pushChannels: string[],
  pushTargets?: Record<string, string>,
): { mode: "none" } | { mode: "announce"; targets: Array<{ channel: string; to?: string }> } {
  const norm = pushChannels.map(normalizePushChannelId);
  const selected = PUSH_CHANNEL_OPTIONS.filter((o) => norm.includes(o.id));
  if (selected.length === 0) {
    return { mode: "none" };
  }
  return {
    mode: "announce",
    targets: selected.map((o) => {
      // 钉钉/邮箱等无默认收件人的渠道把用户填的目标带进 targets[].to，
      // 否则后端只能靠 last_chat_id_for 兜底（新账号必失败）。
      const to = (pushTargets?.[o.id] ?? "").trim();
      return to ? { channel: o.id, to } : { channel: o.id };
    }),
  };
}

/** 后端 delivery.targets[].to → 表单「推送目标」回填。 */
export function parsePushTargetsFromDelivery(delivery?: {
  targets?: Array<{ channel: string; to?: string }>;
}): Record<string, string> {
  const out: Record<string, string> = {};
  if (!Array.isArray(delivery?.targets)) return out;
  for (const t of delivery.targets) {
    const id = normalizePushChannelId(t.channel);
    const to = (t.to ?? "").trim();
    if (id && to && !out[id]) out[id] = to;
  }
  return out;
}

/** 后端 delivery.targets → 表单开关回填（兼容源 openclaw-weixin 与对话创建顶层 channel 形态）。 */
export function parsePushChannelsFromDelivery(delivery?: {
  targets?: Array<{ channel: string }>;
  mode?: string;
  channel?: string;
}): string[] {
  if (!delivery || delivery.mode !== "announce") return [];
  if (Array.isArray(delivery.targets) && delivery.targets.length > 0) {
    const out: string[] = [];
    for (const t of delivery.targets) {
      const id = normalizePushChannelId(t.channel);
      if (PUSH_CHANNEL_OPTIONS.some((o) => o.id === id) && !out.includes(id)) out.push(id);
    }
    return out;
  }
  const top = typeof delivery.channel === "string" ? normalizePushChannelId(delivery.channel) : "";
  if (top && PUSH_CHANNEL_OPTIONS.some((o) => o.id === top)) return [top];
  return [];
}

export type PushBindingMap = Record<string, { bound: boolean }>;

/** 提示词预设模板（只留字段头，不带“请按照以下规则…”指令头，避免模型误以为要再建任务）。 */
// 对话创建（通过对话创建）用的 CHAT_CREATE_PREFILL_BASE 是聊天框骨架，此处是表单提示词骨架，两者同源不同槽位。
// 当前口径：去掉首行指令（如“请按照以下规则创建定时任务：”）与示例正文，仅保留空头由用户填写。
export const REGULAR_PROMPT_PRESET = `任务目标：
任务规则：
执行要点：
输出要求：`;

export const MONITOR_PROMPT_PRESET = `监控标的：
监控规则：
监控频率：
监控区间：
输出规则：`;

/** 老预设首行指令（兼容清洗用：提交前剥掉，老草稿也能洗掉）。 */
const LEGACY_REGULAR_HEADER = "请按照以下规则创建定时任务：";
const LEGACY_MONITOR_HEADER = "请按照以下规则创建监控任务：";

/** 提交前清洗提示词：去掉老预设首行指令，保留实质内容。 */
export function stripLegacyPresetHeader(prompt: string): string {
  let s = prompt;
  if (s.startsWith(LEGACY_REGULAR_HEADER)) s = s.slice(LEGACY_REGULAR_HEADER.length);
  else if (s.startsWith(LEGACY_MONITOR_HEADER)) s = s.slice(LEGACY_MONITOR_HEADER.length);
  return s.replace(/^\r?\n/, "");
}

/** 判断提示词是否为 pristine（空或等于任一预设，可安全自动替换；兼容老预设）。 */
export function isPristinePrompt(prompt: string): boolean {
  if (prompt === "" || prompt === REGULAR_PROMPT_PRESET || prompt === MONITOR_PROMPT_PRESET)
    return true;
  const stripped = stripLegacyPresetHeader(prompt);
  return stripped === REGULAR_PROMPT_PRESET || stripped === MONITOR_PROMPT_PRESET;
}

export interface CronDraft {
  taskName: string;
  prompt: string;
  scheduleMode: "regular" | "monitor";
  regularCadence: RegularCadence;
  dailyTime: string;
  hourlyTradingOnly: boolean;
  weeklyTime: string;
  weeklyWeekdays: number[];
  monthlyDays: number[];
  monthlyTime: string;
  onceDate: string;
  onceTime: string;
  customExpr: string;
  customTz: string;
  monitorInterval: number;
  monitorCadence: "byMinute" | "byHour";
  monitorActiveStart: string;
  monitorActiveEnd: string;
  monitorWeekdays: number[];
  tradingDayOnly: boolean;
  endRepeat: "never" | "onDate";
  endRepeatDate: string;
  sessionTarget: "main" | "isolated" | "session";
  sessionThreadId: string;
  wakeMode: "now" | "next-heartbeat";
  model: string;
  thinking: string;
  lightContext: boolean;
  timeoutSeconds: string;
  deliveryMode: "none" | "webhook" | "announce";
  deliveryTo: string;
  /** 综合助手推送渠道（wecom/weixin/feishu/dingtalk/email 可选；空=不推送）。 */
  pushChannels: string[];
  /** 各渠道的显式投递目标（钉钉 user:/group:、邮箱收件地址）；键为渠道 id。 */
  pushTargets: Record<string, string>;
  failureAfter: string;
  failureTo: string;
  failureCooldown: string;
  cwd: string;
  deleteAfterRun: boolean;
  enabled: boolean;
  modelOptions: string[];
}

const WEEKDAY_LABELS = ["一", "二", "三", "四", "五", "六", "日"];

function todayStr(): string {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

export function defaultDraft(): CronDraft {
  return {
    taskName: "",
    prompt: "",
    scheduleMode: "regular",
    regularCadence: "daily",
    dailyTime: "09:00",
    hourlyTradingOnly: false,
    weeklyTime: "09:00",
    weeklyWeekdays: [1, 2, 3, 4, 5],
    monthlyDays: [1],
    monthlyTime: "09:00",
    onceDate: todayStr(),
    onceTime: "09:00",
    customExpr: "0 9 * * *",
    customTz: "",
    monitorInterval: 5,
    monitorCadence: "byMinute",
    monitorActiveStart: "09:30",
    monitorActiveEnd: "15:00",
    monitorWeekdays: [1, 2, 3, 4, 5],
    tradingDayOnly: false,
    endRepeat: "never",
    endRepeatDate: todayStr(),
    sessionTarget: "isolated",
    sessionThreadId: "",
    wakeMode: "now",
    model: "",
    thinking: "",
    lightContext: false,
    timeoutSeconds: "",
    deliveryMode: "none",
    deliveryTo: "",
    pushChannels: [],
    pushTargets: {},
    failureAfter: "",
    failureTo: "",
    failureCooldown: "",
    cwd: "",
    deleteAfterRun: false,
    enabled: true,
    modelOptions: [],
  };
}

/** 后端任务 → 表单回填（尽力反解；反解不出的 cron 落到 custom）。 */
export function draftFromJob(job: CronJob): CronDraft {
  const d = defaultDraft();
  d.taskName = job.name;
  d.enabled = job.enabled;
  d.deleteAfterRun = job.deleteAfterRun ?? false;
  const st = job.sessionTarget ?? "isolated";
  d.sessionTarget = st === "main" ? "main" : st.startsWith("session:") ? "session" : "isolated";
  d.sessionThreadId = st.startsWith("session:") ? st.slice("session:".length) : "";
  d.wakeMode = job.wakeMode === "nextHeartbeat" ? "next-heartbeat" : "now";
  if (job.payload.kind === "agentTurn") {
    d.prompt = job.payload.message;
    d.model = job.payload.model ?? "";
    d.thinking = job.payload.thinking ?? "";
    d.lightContext = job.payload.lightContext ?? false;
    d.timeoutSeconds =
      job.payload.timeoutSeconds != null ? String(job.payload.timeoutSeconds) : "";
  } else {
    d.prompt = job.payload.text;
  }
  // toolsAllow 白名单已去除：历史任务若带该字段直接忽略，技能以提示词内 `[skill ... meta="..."/]` 标签（框内 chip 块）为准。
  d.deliveryMode = job.delivery?.mode ?? "none";
  d.deliveryTo = job.delivery?.to ?? "";
  // 推送渠道回填：targets 非空为唯一来源（兼容源 openclaw-weixin 别名归一）；
  // webhook 目标单独保留在 deliveryTo，IM 渠道进 pushChannels。
  d.pushChannels = parsePushChannelsFromDelivery(
    job.delivery as { targets?: Array<{ channel: string }>; mode?: string; channel?: string } | undefined,
  );
  // 显式目标回填：钉钉 user:/group:、邮箱收件地址（留空表示走后端默认兜底）。
  d.pushTargets = parsePushTargetsFromDelivery(
    job.delivery as { targets?: Array<{ channel: string; to?: string }> } | undefined,
  );
  {
    const tgts = (job.delivery as { targets?: Array<{ channel: string; to?: string }> } | undefined)?.targets ?? [];
    const webhookTgt = tgts.find((t) => normalizePushChannelId(t.channel) === "webhook" && (t.to ?? "").trim());
    if (webhookTgt?.to) {
      d.deliveryMode = "webhook";
      d.deliveryTo = webhookTgt.to;
    } else if ((job.delivery as { mode?: string } | undefined)?.mode === "webhook") {
      d.deliveryMode = "webhook";
    } else if (d.pushChannels.length > 0) {
      d.deliveryMode = "announce";
    } else {
      d.deliveryMode = (job.delivery?.mode as CronDraft["deliveryMode"]) ?? "none";
      if (d.deliveryMode !== "webhook" && d.deliveryMode !== "announce") d.deliveryMode = "none";
    }
  }
  d.failureAfter = job.failureAlert?.after != null ? String(job.failureAlert.after) : "";
  d.failureTo = job.failureAlert?.to ?? "";
  d.cwd = job.cwd ?? "";
  d.tradingDayOnly = job.schedule.tradingDayOnly ?? false;
  if (job.validTo) {
    d.endRepeat = "onDate";
    d.endRepeatDate = job.validTo.slice(0, 10);
  }
  const s = job.schedule;
  d.scheduleMode = s.mode === "monitor" ? "monitor" : "regular";
  if (s.kind === "at") {
    d.regularCadence = "once";
    const ms = Date.parse(s.at);
    if (Number.isFinite(ms)) {
      const t = new Date(ms);
      const p = (n: number) => String(n).padStart(2, "0");
      d.onceDate = `${t.getFullYear()}-${p(t.getMonth() + 1)}-${p(t.getDate())}`;
      d.onceTime = `${p(t.getHours())}:${p(t.getMinutes())}`;
    }
  } else if (s.kind === "every") {
    d.scheduleMode = "monitor";
    const mins = Math.round(s.everyMs / 60000);
    if (mins % 60 === 0 && mins >= 60) {
      d.monitorCadence = "byHour";
      d.monitorInterval = Math.min(24, mins / 60);
    } else {
      d.monitorCadence = "byMinute";
      d.monitorInterval = Math.min(60, Math.max(1, mins));
    }
    if (s.activeHours) {
      d.monitorActiveStart = s.activeHours.start;
      d.monitorActiveEnd = s.activeHours.end;
    }
    if (s.weekdays && s.weekdays.length > 0 && s.weekdays.length < 7) {
      d.monitorWeekdays = [...new Set(s.weekdays.map((x) => (x === 0 ? 7 : x)))].sort((a, b) => a - b);
    }
  } else {
    const m = s.expr.match(/^(\d+) (\d+) \* \* \*$/) ?? s.expr.match(/^(\S+) (\S+) \* \* \*$/) as RegExpMatchArray | null;
    if (s.expr === "0 * * * *") {
      d.regularCadence = "hourly";
      d.hourlyTradingOnly = s.tradingDayOnly ?? false;
    } else if (m) {
      d.regularCadence = "daily";
      d.dailyTime = `${m[2]!.padStart(2, "0")}:${m[1]!.padStart(2, "0")}`;
    } else {
      const wm = s.expr.match(/^\S+ \S+ \* \* ([\d,\-]+)$/);
      const mm = s.expr.match(/^\S+ \S+ ([\d,]+) \* \*$/);
      if (wm) {
        d.regularCadence = "weekly";
        const parts = wm[1]!.split(/[,-]/).map((x) => parseInt(x, 10)).filter((n) => n >= 0 && n <= 7);
        d.weeklyWeekdays = [...new Set(parts.map((n) => (n === 0 ? 7 : n)))].sort((a, b) => a - b);
        const t = s.expr.split(/\s+/);
        d.weeklyTime = `${t[1]!.padStart(2, "0")}:${t[0]!.padStart(2, "0")}`;
      } else if (mm) {
        d.regularCadence = "monthly";
        d.monthlyDays = mm[1]!.split(",").map((x) => parseInt(x, 10)).filter((n) => n >= 1 && n <= 31);
        const t = s.expr.split(/\s+/);
        d.monthlyTime = `${t[1]!.padStart(2, "0")}:${t[0]!.padStart(2, "0")}`;
      } else {
        d.regularCadence = "custom";
        d.customExpr = s.expr;
        d.customTz = s.tz ?? "";
      }
    }
  }
  return d;
}

function toCronDow(monDays: number[]): string {
  // 1-7（周一-周日）→ cron 0-6（周日=0）
  const js = [...new Set(monDays.map((d) => (d === 7 ? 0 : d)))].sort((a, b) => a - b);
  if (js.length === 7 || js.length === 0) return "*";
  return js.join(",");
}

/** 表单 → 后端 CreateCronJob（cadence 映射；custom 仅支持手写 cron，反解失败由后端 400 报错）。 */
export function buildJob(d: CronDraft): CreateCronJob {
  const tradingOnly = d.scheduleMode === "monitor" ? d.tradingDayOnly : d.hourlyTradingOnly || d.tradingDayOnly;
  let schedule: CreateCronJob["schedule"];
  if (d.scheduleMode === "monitor") {
    const everyMs =
      d.monitorCadence === "byMinute" ? d.monitorInterval * 60000 : d.monitorInterval * 3600000;
    const wd = d.monitorWeekdays;
    schedule = {
      kind: "every",
      everyMs,
      weekdays: wd.length === 7 ? undefined : wd.map((x) => (x === 7 ? 0 : x)),
      mode: "monitor",
      tradingDayOnly: d.tradingDayOnly,
      activeHours: { start: d.monitorActiveStart || "00:00", end: d.monitorActiveEnd || "23:59" },
    };
  } else if (d.regularCadence === "once") {
    schedule = {
      kind: "at",
      at: `${d.onceDate}T${d.onceTime}:00+08:00`,
      mode: "regular",
    };
  } else if (d.regularCadence === "hourly") {
    schedule = { kind: "cron", expr: "0 * * * *", mode: "regular", tradingDayOnly: tradingOnly };
  } else if (d.regularCadence === "daily") {
    const [h, m] = d.dailyTime.split(":");
    schedule = {
      kind: "cron",
      expr: `${Number(m ?? 0)} ${Number(h ?? 9)} * * *`,
      mode: "regular",
      tradingDayOnly: tradingOnly,
    };
  } else if (d.regularCadence === "weekly") {
    const [h, m] = d.weeklyTime.split(":");
    schedule = {
      kind: "cron",
      expr: `${Number(m ?? 0)} ${Number(h ?? 9)} * * ${toCronDow(d.weeklyWeekdays)}`,
      mode: "regular",
    };
  } else if (d.regularCadence === "monthly") {
    const [h, m] = d.monthlyTime.split(":");
    const days = d.monthlyDays.length > 0 ? [...d.monthlyDays].sort((a, b) => a - b).join(",") : "1";
    schedule = { kind: "cron", expr: `${Number(m ?? 0)} ${Number(h ?? 9)} ${days} * *`, mode: "regular" };
  } else {
    schedule = {
      kind: "cron",
      expr: d.customExpr.trim(),
      tz: undefined,
      mode: "regular",
      tradingDayOnly: tradingOnly,
    };
  }
  // 隐藏配置项一律走默认值（对齐源：无 webhook/会话/失败告警/有效期起等概念）：
  // sessionTarget=isolated、wakeMode=now、thinking/lightContext/timeout 置空、
  // delivery 仅走推送渠道、failureAlert 置空、deleteAfterRun=false、customTz 置空。
  return {
    name: d.taskName.trim(),
    enabled: d.enabled,
    deleteAfterRun: false,
    schedule,
    sessionTarget: "isolated",
    wakeMode: "now",
    payload: {
      kind: "agentTurn",
      message: stripLegacyPresetHeader(d.prompt).trim(),
      model: d.model.trim() || undefined,
      thinking: undefined,
      lightContext: undefined,
      timeoutSeconds: undefined,
    },
    delivery: (() => {
      // 仅推送渠道（IM）：有选中走 announce + targets，无选中不下发 delivery。
      const im = buildDeliveryFromPushChannels(d.pushChannels, d.pushTargets);
      if (im.mode === "announce") {
        return { mode: "announce", targets: [...im.targets] } as CreateCronJob["delivery"];
      }
      return undefined;
    })(),
    failureAlert: undefined,
    validTo: d.endRepeat === "onDate" && d.endRepeatDate ? d.endRepeatDate : undefined,
    cwd: d.cwd || undefined,
  };
}

function WeekdayButtons(props: {
  selected: number[];
  onChange: (v: number[]) => void;
  disabled?: boolean;
}): React.JSX.Element {
  return (
    <div className="cron-create__weekdays">
      {WEEKDAY_LABELS.map((label, i) => {
        const cronDay = i + 1;
        const active = props.selected.includes(cronDay);
        return (
          <button
            key={label}
            type="button"
            className={active ? "cron-create__weekday-btn cron-create__weekday-btn--active" : "cron-create__weekday-btn"}
            disabled={props.disabled}
            onClick={() => {
              if (props.disabled) return;
              const next = active
                ? props.selected.filter((x) => x !== cronDay)
                : [...props.selected, cronDay];
              props.onChange(next.length > 0 ? next : props.selected);
            }}
          >
            {label}
          </button>
        );
      })}
    </div>
  );
}

export function CronForm(props: {
  initial: CronJob | null;
  preset?: Partial<CronDraft> | null;
  busy: boolean;
  workspaces: Workspace[];
  /** 当前工作空间 cwd（默认选中用；无则取 workspaces[0]）。 */
  currentCwd?: string | null;
  onSubmit: (v: CreateCronJob) => Promise<string | null>;
  onClose: () => void;
  onTestRun?: () => void;
}): React.JSX.Element {
  const [f, setF] = useState<CronDraft>(() => {
    if (props.preset) {
      const base = { ...defaultDraft(), ...props.preset };
      if (!base.prompt) base.prompt = base.scheduleMode === "monitor" ? MONITOR_PROMPT_PRESET : REGULAR_PROMPT_PRESET;
      if (!base.cwd && props.currentCwd) base.cwd = props.currentCwd;
      return base;
    }
    if (props.initial) return draftFromJob(props.initial);
    const base = defaultDraft();
    // 新建默认填常规预设（对标源 openCronCreate prompt=REGULAR_PROMPT_VALUE）。
    base.prompt = REGULAR_PROMPT_PRESET;
    if (props.currentCwd) base.cwd = props.currentCwd;
    return base;
  });
  const [serverError, setServerError] = useState("");
  const [localErrors, setLocalErrors] = useState<string[]>([]);
  // 顶部提示条（对标源 cron-create.ts showAlert）：仅新建态展示，弹框内“不再提示”关闭；
  // 弹框每次打开重新挂载，关闭标记自动重置。
  const [alertDismissed, setAlertDismissed] = useState(false);
  // 推送绑定：weixin/feishu/wecom 走三平台账号数判定，未绑定置灰引导去绑定；
  // 打开弹窗即刷新（对标源 refreshCronPushBinding 四入口）。
  const [pushBinding, setPushBinding] = useState<PushBindingMap>({});
  const [modelItems, setModelItems] = useState<Array<{ id: string; label: string }>>([]);
  const skillCwd = f.cwd || props.currentCwd || props.workspaces[0]?.cwd;
  const { skillItems, skillOptions, refreshSkills } = useComposerSkills(skillCwd);

  const set = <K extends keyof CronDraft>(k: K, val: CronDraft[K]) =>
    setF((prev) => ({ ...prev, [k]: val }));

  // 提示词富输入：Quill + skill-chip blot，存带元数据的标签，框内显示为块（对标源 insertSkill 写框内）。
  const promptEditorRef = useRef<CronPromptEditorHandle | null>(null);

  // 工作空间异步到达后回填默认（仅新建且仍为空时；编辑态保留原值不覆盖）。
  // 对标源 openCronCreate workspace=currentAgentId：默认选中当前工作空间，无“默认”空选项。
  useEffect(() => {
    if (props.initial) return;
    if (f.cwd) return;
    const fallback = props.currentCwd || props.workspaces[0]?.cwd || "";
    if (fallback) setF((prev) => (prev.cwd ? prev : { ...prev, cwd: fallback }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.currentCwd, props.workspaces]);

  useEffect(() => {
    void fetchModels()
      .then((r) => {
        // 对齐 Composer：id 用服务端 id（含 gildata/ 前缀），label 用 displayName；提交时 splitModelRef 拆 provider/model。
        const items = r.items
          .filter((m) => !m.hidden)
          .map((m) => ({ id: m.id || m.model, label: m.displayName || m.model || m.id }))
          .filter((x) => !!x.id);
        setModelItems(items);
        setF((prev) => ({ ...prev, modelOptions: items.map((x) => x.id) }));
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const [status, weixin, feishu, wecom, dingtalk, email] = await Promise.all([
          fetchChannelStatus().catch(() => null),
          fetchWeixinAccounts().catch(() => []),
          fetchFeishuAccounts().catch(() => []),
          fetchWecomAccounts().catch(() => []),
          fetchDingtalkAccounts().catch(() => []),
          fetchEmailBinding().catch(() => null),
        ]);
        if (cancelled) return;
        const next: PushBindingMap = {
          weixin: { bound: (weixin?.length ?? 0) > 0 },
          feishu: { bound: (feishu?.length ?? 0) > 0 },
          wecom: { bound: (wecom?.length ?? 0) > 0 },
          dingtalk: { bound: (dingtalk?.length ?? 0) > 0 },
          email: { bound: !!email },
        };
        // status 兜底：账号数为 0 但 status 顯示已連接時仍視為綁定，避免誤置灰。
        if (status) {
          if ((status.weixinAccounts ?? 0) > 0) next.weixin = { bound: true };
          if ((status.feishuAccounts ?? 0) > 0) next.feishu = { bound: true };
          if ((status.wecomAccounts ?? 0) > 0) next.wecom = { bound: true };
          if ((status.dingtalkAccounts ?? 0) > 0) next.dingtalk = { bound: true };
          if ((status.emailBindings ?? 0) > 0) next.email = { bound: true };
        }
        setPushBinding(next);
      } catch {
        if (!cancelled) setPushBinding({});
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  function togglePushChannel(channelId: string): void {
    const id = normalizePushChannelId(channelId);
    const bound = pushBinding[id]?.bound ?? true;
    if (!bound) return;
    setF((prev) => {
      const has = prev.pushChannels.map(normalizePushChannelId).includes(id);
      const nextChannels = has
        ? prev.pushChannels.filter((x) => normalizePushChannelId(x) !== id)
        : [...prev.pushChannels, id];
      // 开启微信时低于 30min 下限同步抬升（对标源 toggle 内 clamp）。
      const nextInterval = clampMonitorIntervalForWeixin({
        pushChannels: nextChannels,
        monitorCadence: prev.monitorCadence,
        monitorInterval: prev.monitorInterval,
      });
      return { ...prev, pushChannels: nextChannels, monitorInterval: nextInterval };
    });
  }

  const modelDropdownItems = useMemo(() => {
    // 模型 icon 为渐变首字色块（对齐 Composer），空值不配 icon 让触发器只显示“自动”文字。
    const toItem = (id: string, label: string) =>
      id
        ? {
            id,
            label,
            icon: { kind: "initial" as const, value: label, backgroundColor: MODEL_ICON_BG },
          }
        : { id, label };
    const base = [
      toItem("", "自动"),
      ...modelItems.map((m) => toItem(m.id, m.label)),
    ];
    if (f.model && !base.some((x) => x.id === f.model)) {
      base.splice(1, 0, toItem(f.model, f.model));
    }
    return base;
  }, [modelItems, f.model]);
  function validate(): string[] {
    const problems: string[] = [];
    if (!f.taskName.trim()) problems.push("任务名称必填");
    if (!f.prompt.trim()) problems.push("提示词必填");
    if (!f.cwd.trim()) problems.push("工作空间必选");
    if (f.regularCadence === "custom" && f.scheduleMode === "regular" && !f.customExpr.trim())
      problems.push("自定义 cron 表达式必填");
    if (f.endRepeat === "onDate" && !f.endRepeatDate) problems.push("请选择结束日期");
    // 单次时间必须在将来：过期时间建出来永远不会触发（后端 compute_next_run 返回 None），
    // 前端先拦一道，后端 validate_spec 也会 400 兜底。
    if (f.scheduleMode === "regular" && f.regularCadence === "once") {
      const at = Date.parse(`${f.onceDate}T${f.onceTime}:00+08:00`);
      if (!Number.isFinite(at)) problems.push("单次执行时间格式不正确");
      else if (at <= Date.now()) problems.push("单次执行时间已过期，请选择将来的时间");
    }
    // 微信推送间隔下限（对标源 validateCronDraft：含微信 + 分钟单位 + <30 拒绝）。
    {
      const weixinOn = f.pushChannels.map(normalizePushChannelId).includes(WEIXIN_PUSH_CHANNEL_ID);
      if (weixinOn && f.scheduleMode === "monitor" && f.monitorCadence === "byMinute" && f.monitorInterval < WEIXIN_MIN_MONITOR_INTERVAL_MINUTES) {
        problems.push(`受微信平台限制，含微信推送的监控任务间隔最低为每${WEIXIN_MIN_MONITOR_INTERVAL_MINUTES}分钟一次`);
      }
    }
    return problems;
  }

  async function submit(): Promise<void> {
    setServerError("");
    const problems = validate();
    setLocalErrors(problems);
    if (problems.length > 0) return;
    const err = await props.onSubmit(buildJob(f));
    setServerError(err ?? "");
  }

  const isEdit = !!props.initial;
  // 常规/监控切换时提示词联动（对标源 onScheduleModeChange）：
  // 仅新建 + pristine（空或等于任一预设）自动换模板；编辑态或 dirty 保留原值不覆盖。
  function handleScheduleModeChange(next: CronDraft["scheduleMode"]): void {
    if (next === f.scheduleMode) return;
    setF((prev) => {
      const pristine = !prev.prompt.trim() || isPristinePrompt(prev.prompt);
      if (!props.initial && pristine) {
        return {
          ...prev,
          scheduleMode: next,
          prompt: next === "monitor" ? MONITOR_PROMPT_PRESET : REGULAR_PROMPT_PRESET,
        };
      }
      return { ...prev, scheduleMode: next };
    });
  }
  const cadenceItems = [
    { id: "once", label: "单次" },
    { id: "hourly", label: "每小时" },
    { id: "daily", label: "每天" },
    { id: "weekly", label: "每周" },
    { id: "monthly", label: "每月" },
    { id: "custom", label: "自定义" },
  ];
  const cadenceLabel =
    cadenceItems.find((o) => o.id === f.regularCadence)?.label ?? "每天";

  return (
    <>
      {!isEdit && !alertDismissed && (
        <div className="cron-create__alert" role="status">
          <span className="cron-create__alert-icon">
            <svg xmlns="http://www.w3.org/2000/svg" width="22" height="22" viewBox="0 0 22 22" fill="none">
              <path fillRule="evenodd" clipRule="evenodd" d="M1.375 11C1.375 5.68427 5.68426 1.375 11 1.375C16.3157 1.375 20.625 5.68427 20.625 11C20.625 16.3158 16.3157 20.625 11 20.625C5.68426 20.625 1.375 16.3158 1.375 11Z" fill="#0080FF" />
              <path d="M10.1755 15.8127V10.3127C10.1755 9.85711 10.5444 9.48828 11 9.48828C11.4556 9.48828 11.8245 9.85711 11.8245 10.3127V15.8127C11.8245 16.2684 11.4556 16.6372 11 16.6372C10.5444 16.6372 10.1755 16.2684 10.1755 15.8127Z" fill="white" />
              <path d="M12.237 6.7375C12.237 7.42095 11.6829 7.975 10.9995 7.975C10.316 7.975 9.76196 7.42095 9.76196 6.7375C9.76196 6.05405 10.316 5.5 10.9995 5.5C11.6829 5.5 12.237 6.05405 12.237 6.7375Z" fill="white" />
              <path d="M10.8726 7.96829C10.2904 7.9089 9.82792 7.44658 9.76868 6.86441L9.76196 6.73817C9.76196 6.05464 10.3166 5.5 11.0001 5.5L11.1264 5.50671C11.7503 5.57022 12.237 6.09746 12.237 6.73817L12.2302 6.86441C12.1668 7.48818 11.6406 7.97473 11.0001 7.975L10.8726 7.96829Z" fill="white" />
            </svg>
          </span>
          <span className="cron-create__alert-text">建议添加技能提升处理效果，点击「技能」快速引用</span>
          <button
            type="button"
            className="cron-create__alert-action"
            onClick={() => setAlertDismissed(true)}
          >
            不再提示
          </button>
        </div>
      )}
      <div className="cron-create__split">
        <div className="cron-create__prompt-section">
          <div className="cron-create__prompt-head">
            <label className="cron-create__prompt-title">提示词</label>
            {!isEdit && (
              <button
                type="button"
                className="cron-create__prompt-preset-btn"
                title="填入当前模式（常规/监控）的预设模板"
                onClick={() =>
                  set("prompt", f.scheduleMode === "monitor" ? MONITOR_PROMPT_PRESET : REGULAR_PROMPT_PRESET)
                }
              >
                使用预设模板
              </button>
            )}
          </div>
          <div className="cron-create__prompt-input-wrap">
            <CronPromptEditor
              ref={promptEditorRef}
              value={f.prompt}
              placeholder="请输入提示词"
              disabled={props.busy}
              onChange={(v) => set("prompt", v)}
            />
            <div className="cron-create__toolbar">
              <DropdownSelect
                items={modelDropdownItems}
                value={f.model}
                placeholder="模型：自动"
                showSelectedValue
                panelWidth="260px"
                panelZIndex={1100}
                searchable={false}
                footerLabel=""
                onChange={(d) => set("model", d.value)}
              />
              <div className="cron-create__toolbar-divider" />
              <DropdownSelect
                items={skillItems}
                value=""
                showSelectedValue={false}
                triggerLabel="技能"
                triggerIcon={{ kind: "node", node: <SkillTriggerIcon /> }}
                searchable={skillItems.length > 0}
                searchPlaceholder="搜索技能名称"
                panelWidth="280px"
                panelZIndex={1100}
                footerLabel=""
                onOpenChange={(open) => {
                  if (open) refreshSkills();
                }}
                onChange={({ item }) => {
                  if (!item) return;
                  const opt = skillOptions.find(
                    (o) => o.skillKey === item.id || o.name === item.label,
                  );
                  promptEditorRef.current?.insertSkill({
                    skillKey: item.id,
                    name: item.label || item.id,
                    description: item.description,
                    ...(opt?.path ? { path: opt.path } : {}),
                  });
                }}
              />
            </div>
          </div>
        </div>

        <div className="cron-create__config-section">
          <div className="cron-create__field">
            <label className="cron-create__label">
              任务名称<span className="cron-create__required">*</span>
            </label>
            <input
              className="cron-create__input"
              value={f.taskName}
              placeholder="请输入任务名称"
              onChange={(e) => set("taskName", e.target.value)}
            />
          </div>

          <div className="cron-create__field">
            <label className="cron-create__label">
              工作空间<span className="cron-create__required">*</span>
            </label>
            <select
              className="cron-create__input"
              value={f.cwd}
              required
              onChange={(e) => set("cwd", e.target.value)}
            >
              <option value="" disabled>
                请选择工作空间
              </option>
              {!f.cwd ? null : props.workspaces.some((w) => w.cwd === f.cwd) ? null : (
                <option value={f.cwd}>存量（{f.cwd}）</option>
              )}
              {props.workspaces.map((w) => (
                <option key={w.id} value={w.cwd}>
                  {w.name}（{w.cwd}）
                </option>
              ))}
            </select>
          </div>

          <div className="cron-create__push-section">
            <div className="cron-create__push-head">
              <label className="cron-create__label">推送方式</label>
              <span className="cron-create__push-hint">任务完成后将结果投递至已绑定账号</span>
            </div>
            <div className="cron-create__push-grid">
              {PUSH_CHANNEL_OPTIONS.map((option) => {
                const bound = pushBinding[option.id]?.bound ?? true;
                const checked =
                  f.pushChannels.map(normalizePushChannelId).includes(option.id) &&
                  bound;
                const cellDisabled = !bound;
                return (
                  <label
                    key={option.id}
                    className={`cron-create__push-cell${!bound ? " cron-create__push-cell--unbound" : ""}`}
                    title={bound ? option.label : `${option.label}（未绑定）`}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={cellDisabled}
                      onChange={() => {
                        if (!cellDisabled) togglePushChannel(option.id);
                      }}
                    />
                    {PUSH_CHANNEL_ICONS[option.id] ? (
                      <img className="cron-create__push-img" src={PUSH_CHANNEL_ICONS[option.id]} alt="" />
                    ) : (
                      <span className="cron-create__push-icon">{option.label.slice(0, 1)}</span>
                    )}
                    <span className="cron-create__push-name">{option.label}</span>
                    {!bound && (
                      <span className="cron-create__push-suffix">（未绑定）</span>
                    )}
                    {!bound && (
                      <a
                        className="cron-create__push-bind-link"
                        onClick={(e) => {
                          e.preventDefault();
                          window.location.hash = "#/personal/integration-assistant";
                        }}
                      >
                        去绑定
                      </a>
                    )}
                  </label>
                );
              })}
            </div>
            {f.pushChannels.map(normalizePushChannelId).includes(WEIXIN_PUSH_CHANNEL_ID) && (
              <p className="cron-create__monitor-hint">
                受微信平台限制，单个监控任务推送间隔最低为 每{WEIXIN_MIN_MONITOR_INTERVAL_MINUTES}分钟一次，更高频请改用其他推送渠道。
              </p>
            )}
            {/* 钉钉/邮箱没有可推导的默认收件人，必须允许用户显式填目标（写进 targets[].to）。 */}
            {f.pushChannels
              .map(normalizePushChannelId)
              .filter((id, i, arr) => PUSH_TARGET_REQUIRED_CHANNELS[id] && arr.indexOf(id) === i)
              .map((id) => {
                const cfg = PUSH_TARGET_REQUIRED_CHANNELS[id];
                const label = PUSH_CHANNEL_OPTIONS.find((o) => o.id === id)?.label ?? id;
                return (
                  <label className="cron-create__field cron-create__push-target" key={`push-target-${id}`}>
                    <span className="cron-create__label">{label}推送目标</span>
                    <input
                      className="cron-create__input"
                      value={f.pushTargets[id] ?? ""}
                      placeholder={cfg.placeholder}
                      onChange={(e) =>
                        setF((prev) => ({
                          ...prev,
                          pushTargets: { ...prev.pushTargets, [id]: e.target.value },
                        }))
                      }
                    />
                    <span className="cron-create__push-hint">{cfg.hint}</span>
                  </label>
                );
              })}
          </div>

          <div className="cron-create__field cron-create__field--schedule">
            <label className="cron-create__label">
              执行频率<span className="cron-create__required">*</span>
            </label>
            <div className="cron-create__schedule-segmented">
              {(["regular", "monitor"] as const).map((m) => (
                <button
                  key={m}
                  type="button"
                  className={
                    f.scheduleMode === m
                      ? "cron-create__schedule-tab cron-create__schedule-tab--active"
                      : "cron-create__schedule-tab"
                  }
                  onClick={() => handleScheduleModeChange(m)}
                >
                  {m === "regular" ? "常规" : "监控"}
                </button>
              ))}
            </div>
            <div className="cron-create__schedule-lines">
              {f.scheduleMode === "regular" ? (
                <>
                  <div className="cron-create__schedule-line">
                    <span className="cron-create__schedule-line-label">执行时间</span>
                    <div className="cron-create__select-wrap" style={{ minWidth: 140 }}>
                      <select
                        className="cron-create__select"
                        value={f.regularCadence}
                        onChange={(e) => {
                          const v = e.target.value as CronDraft["regularCadence"];
                          setF((prev) => {
                            const keep = v === "hourly" || v === "daily";
                            return {
                              ...prev,
                              regularCadence: v,
                              tradingDayOnly: keep ? prev.tradingDayOnly : false,
                              hourlyTradingOnly: keep ? prev.tradingDayOnly : false,
                            };
                          });
                        }}
                      >
                        {cadenceItems.map((o) => (
                          <option key={o.id} value={o.id}>
                            {o.label}
                          </option>
                        ))}
                      </select>
                    </div>
                    {f.regularCadence === "once" && (
                      <>
                        <input
                          className="cron-create__input"
                          type="date"
                          value={f.onceDate}
                          onChange={(e) => set("onceDate", e.target.value)}
                        />
                        <input
                          className="cron-create__input"
                          type="time"
                          value={f.onceTime}
                          onChange={(e) => set("onceTime", e.target.value)}
                        />
                      </>
                    )}
                    {f.regularCadence === "hourly" && (
                      <span className="cron-create__param-hint">每小时整点执行</span>
                    )}
                    {(f.regularCadence === "daily" ||
                      f.regularCadence === "weekly" ||
                      f.regularCadence === "monthly") && (
                      <input
                        className="cron-create__input"
                        type="time"
                        value={
                          f.regularCadence === "daily"
                            ? f.dailyTime
                            : f.regularCadence === "weekly"
                              ? f.weeklyTime
                              : f.monthlyTime
                        }
                        onChange={(e) => {
                          if (f.regularCadence === "daily") set("dailyTime", e.target.value);
                          else if (f.regularCadence === "weekly") set("weeklyTime", e.target.value);
                          else set("monthlyTime", e.target.value);
                        }}
                      />
                    )}
                    {f.regularCadence === "monthly" && (
                      <DropdownSelect
                        items={Array.from({ length: 31 }, (_, i) => ({
                          id: String(i + 1),
                          label: `第${i + 1}天`,
                        }))}
                        value={String(f.monthlyDays[0] ?? 1)}
                        values={f.monthlyDays.map(String)}
                        multiple
                        triggerLabel={
                          f.monthlyDays.length === 1
                            ? `第${f.monthlyDays[0]}天`
                            : `第${f.monthlyDays[0]}天 +${f.monthlyDays.length - 1}`
                        }
                        searchable={false}
                        panelWidth="140px"
                        panelMaxHeight="280px"
                        panelZIndex={1100}
                        hideCheckmark
                        footerLabel=""
                        onChange={(d: DropdownSelectChangeDetail) => {
                          const next = (d.values ?? [])
                            .map((x) => parseInt(x, 10))
                            .filter((n) => n >= 1 && n <= 31);
                          set("monthlyDays", next.length > 0 ? next : [1]);
                        }}
                      />
                    )}
                    {(f.regularCadence === "hourly" || f.regularCadence === "daily") && (
                      <label className="cron-create__checkbox-wrap">
                        <input
                          type="checkbox"
                          checked={f.tradingDayOnly}
                          onChange={(e) =>
                            setF((prev) => ({
                              ...prev,
                              tradingDayOnly: e.target.checked,
                              hourlyTradingOnly: e.target.checked,
                            }))
                          }
                        />
                        <span>仅A股交易日执行</span>
                      </label>
                    )}
                  </div>
                  {f.regularCadence === "weekly" && (
                    <div className="cron-create__schedule-line cron-create__schedule-line--weekdays">
                      <WeekdayButtons
                        selected={f.weeklyWeekdays}
                        onChange={(v) => set("weeklyWeekdays", v)}
                      />
                    </div>
                  )}
                  {f.regularCadence === "custom" && (
                    <div className="cron-create__custom">
                      <div className="cron-create__custom-source-section">
                        <label className="cron-create__custom-label" htmlFor="cron-create-custom-source">
                          一句话描述（二期：后端暂未接入，先手写下方 Cron）
                        </label>
                        <div className="cron-create__custom-source-row">
                          <input
                            id="cron-create-custom-source"
                            className="cron-create__input cron-create__custom-source-input"
                            value=""
                            placeholder="如：每个工作日 9 点执行（先手写下方 Cron）"
                            disabled
                          />
                          <button type="button" className="cron-create__btn" disabled>
                            生成预览
                          </button>
                        </div>
                      </div>
                      <div className="cron-create__custom-preview-section">
                        <label className="cron-create__custom-cron-label" htmlFor="cron-create-custom-cron">
                          Cron表达式
                        </label>
                        <input
                          id="cron-create-custom-cron"
                          className="cron-create__input cron-create__custom-cron-input"
                          value={f.customExpr}
                          placeholder="0 9 * * *"
                          onChange={(e) => set("customExpr", e.target.value)}
                        />
                        <p className="cron-create__custom-advanced-hint">
                          示例：<code>0 9 * * 1-5</code> = 工作日每天 09:00
                        </p>
                      </div>
                    </div>
                  )}
                </>
              ) : (
                <div className="cron-create__monitor-panel">
                  <span className="cron-create__panel-title">执行时间</span>
                  <div className="cron-create__monitor-panel-rows">
                    <div className="cron-create__schedule-line cron-create__schedule-line--inner cron-create__schedule-line--monitor-range">
                      <span className="cron-create__schedule-line-label">监控时段</span>
                      <input
                        className="cron-create__input"
                        type="time"
                        value={f.monitorActiveStart}
                        onChange={(e) => set("monitorActiveStart", e.target.value)}
                      />
                      <span>—</span>
                      <input
                        className="cron-create__input"
                        type="time"
                        value={f.monitorActiveEnd}
                        onChange={(e) => set("monitorActiveEnd", e.target.value)}
                      />
                    </div>
                    <div className="cron-create__schedule-line cron-create__schedule-line--inner">
                      <span className="cron-create__param-label cron-create__monitor-interval-label">
                        每隔
                      </span>
                      <input
                        className="cron-create__input"
                        type="number"
                        min={f.pushChannels.map(normalizePushChannelId).includes(WEIXIN_PUSH_CHANNEL_ID) && f.monitorCadence === "byMinute" ? WEIXIN_MIN_MONITOR_INTERVAL_MINUTES : 1}
                        max={f.monitorCadence === "byMinute" ? 60 : 24}
                        value={f.monitorInterval}
                        onChange={(e) => {
                          const raw = Math.max(1, Math.floor(Number(e.target.value) || 1));
                          setF((prev) => ({
                            ...prev,
                            monitorInterval: Math.max(
                              resolveMonitorIntervalMin({
                                pushChannels: prev.pushChannels,
                                monitorCadence: prev.monitorCadence,
                              }),
                              raw,
                            ),
                          }));
                        }}
                      />
                      <select
                        className="cron-create__input cron-create__monitor-unit-select"
                        value={f.monitorCadence}
                        onChange={(e) => {
                          const nextCadence = e.target.value as CronDraft["monitorCadence"];
                          setF((prev) => {
                            const min = resolveMonitorIntervalMin({
                              pushChannels: prev.pushChannels,
                              monitorCadence: nextCadence,
                            });
                            const max = nextCadence === "byMinute" ? 60 : 24;
                            return {
                              ...prev,
                              monitorCadence: nextCadence,
                              monitorInterval: Math.min(max, Math.max(min, prev.monitorInterval)),
                            };
                          });
                        }}
                      >
                        <option value="byMinute">分钟</option>
                        <option value="byHour">小时</option>
                      </select>
                      <label className="cron-create__checkbox-wrap">
                        <input
                          type="checkbox"
                          checked={f.tradingDayOnly}
                          onChange={(e) => {
                            const checked = e.target.checked;
                            setF((prev) => ({
                              ...prev,
                              tradingDayOnly: checked,
                              monitorWeekdays: checked ? [1, 2, 3, 4, 5] : prev.monitorWeekdays,
                            }));
                          }}
                        />
                        <span>仅A股交易日执行</span>
                      </label>
                    </div>
                    {f.pushChannels.map(normalizePushChannelId).includes(WEIXIN_PUSH_CHANNEL_ID) && f.monitorCadence === "byMinute" && (
                      <div className="cron-create__schedule-line cron-create__schedule-line--inner">
                        <span className="cron-create__monitor-hint">
                          受微信平台限制，单个监控任务推送间隔最低为 每{WEIXIN_MIN_MONITOR_INTERVAL_MINUTES}分钟一次，更高频请改用其他推送渠道。
                        </span>
                      </div>
                    )}
                    <div className="cron-create__schedule-line cron-create__schedule-line--inner cron-create__schedule-line--weekdays">
                      <span className="cron-create__schedule-line-label">每周</span>
                      <WeekdayButtons
                        selected={f.tradingDayOnly ? [1, 2, 3, 4, 5] : f.monitorWeekdays}
                        onChange={(v) => set("monitorWeekdays", v)}
                        disabled={f.tradingDayOnly}
                      />
                      {f.tradingDayOnly && (
                        <span className="cron-create__monitor-hint-inline">
                          已启用交易日，锁定可选天数
                        </span>
                      )}
                    </div>
                  </div>
                </div>
              )}
              <div className="cron-create__schedule-line">
                <span className="cron-create__schedule-line-label">结束重复</span>
                {f.scheduleMode === "regular" && f.regularCadence === "once" ? (
                  <p className="cron-create__monitor-hint">单次任务在执行日结束后自动停止</p>
                ) : (
                  <>
                    <select
                      className="cron-create__input cron-create__end-repeat-select"
                      value={f.endRepeat}
                      onChange={(e) => set("endRepeat", e.target.value as CronDraft["endRepeat"])}
                    >
                      <option value="never">永不</option>
                      <option value="onDate">终止于某天</option>
                    </select>
                    {f.endRepeat === "onDate" && (
                      <input
                        className="cron-create__input"
                        type="date"
                        value={f.endRepeatDate}
                        onChange={(e) => set("endRepeatDate", e.target.value)}
                      />
                    )}
                  </>
                )}
              </div>
            </div>
          </div>

        </div>
      </div>

      {localErrors.length > 0 && (
        <div className="cron-create__error">{localErrors.join("；")}</div>
      )}
      {serverError && <div className="cron-create__error">{serverError}</div>}

      <div className="cron-create__footer" slot="footer">
        <div className="cron-create__footer-left">
          {isEdit && props.onTestRun && (
            <button
              type="button"
              className="cron-create__btn"
              disabled={props.busy}
              onClick={props.onTestRun}
            >
              运行测试
            </button>
          )}
        </div>
        <div className="cron-create__footer-right">
          <button type="button" className="cron-create__btn" onClick={props.onClose}>
            {isEdit ? "取消" : "关闭"}
          </button>
          <button
            type="button"
            className="cron-create__btn cron-create__btn--primary"
            disabled={props.busy}
            onClick={() => void submit()}
          >
            {props.busy ? "保存中…" : isEdit ? "保存" : "创建"}
          </button>
        </div>
      </div>
    </>
  );
}
