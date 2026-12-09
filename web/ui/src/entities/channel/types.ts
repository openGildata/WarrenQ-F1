// 渠道绑定实体类型：后端唯一定义见 web/server/src/channels/types.rs + handlers/channels.rs。
// 整条线 camelCase，读字段统一走 field()（见 api/types.ts），不手写蛇形。

import { field } from "../../api/types";

export type ChannelKind = "feishu" | "lark" | "wecom" | "weixin" | "dingtalk" | "email" | "mock";

export type StaticChannelId = ChannelKind | "wechat";

export interface ChannelBinding {
  chatId: string;
  platform?: string;
  threadId?: string;
  model?: string;
  cwd?: string;
  allowedUserIds?: string[];
  updatedAtMs?: number;
}

export interface ChannelStatusSnapshot {
  connected: boolean;
  bindings: number;
  platforms: string[];
  weixinAccounts?: number;
  feishuAccounts?: number;
  wecomAccounts?: number;
  dingtalkAccounts?: number;
  emailConfigured?: boolean;
  emailBindings?: number;
}

export interface WeixinAccount {
  accountId: string;
  userId?: string;
  baseUrl?: string;
  savedAt?: string;
  connected: boolean;
}

export interface FeishuAccount {
  accountId: string;
  appId?: string;
  connected: boolean;
}

export interface WecomAccount {
  accountId: string;
  botId?: string;
  connected: boolean;
}

export interface DingtalkAccount {
  accountId: string;
  clientId?: string;
  connected: boolean;
}

export interface EmailSmtpConfig {
  host: string;
  port: number;
  secure: boolean;
  userMasked: string;
  fromName?: string;
  configured: boolean;
}

export interface EmailBinding {
  email: string;
  verifiedAt: number;
}

export type WeixinQrStatus =
  | "wait"
  | "scaned"
  | "need_verifycode"
  | "expired"
  | "confirmed"
  | "binded_redirect"
  | "gone"
  | "error";

export interface WeixinQrPoll {
  status: string;
  message?: string;
  qrcodeUrl?: string;
  accountId?: string;
  userId?: string;
  alreadyConnected?: boolean;
}

export interface ChannelCardConfig {
  id: StaticChannelId;
  title: string;
  description: string;
  guideUrl?: string;
  order: number;
  enabled: boolean;
}

/** 三卡静态配置：数据/顺序原样迁自源 channel-configs.ts，展示层 React 重写。 */
export const CHANNEL_CONFIGS: ChannelCardConfig[] = [
  {
    id: "weixin",
    title: "微信综合助手集成",
    description: "手机微信扫码直连，收发消息自动回复（扫码/长轮询/真发送已接，图文二期）。",
    guideUrl: "/channels/wechat.html",
    order: 1,
    enabled: true,
  },
  {
    id: "wecom",
    title: "企业微信集成",
    description: "填 Bot ID + Secret 建 WS 长连接，收消息自动回复（aibot 长连接真发送，URL 回调二期）。",
    guideUrl: "/channels/wecom.html",
    order: 2,
    enabled: true,
  },
  {
    id: "feishu",
    title: "飞书集成",
    description: "填 App ID + App Secret 建 WS 长连接，收消息自动回复（tenant_token 真发送，事件订阅选长连接）。",
    guideUrl: "/channels/feishu.html",
    order: 3,
    enabled: true,
  },
  {
    id: "dingtalk",
    title: "钉钉集成",
    description: "填 Client ID + Client Secret 建 Stream 长连接，收消息自动回复（AI Card 流式 + 普通消息降级，附件走 oapi 上传）。",
    guideUrl: "/channels/dingtalk.html",
    order: 4,
    enabled: true,
  },
  {
    id: "email",
    title: "邮箱集成",
    description: "配系统 SMTP 发信 + 验证收件邮箱，定时任务/对话结果单封多附件推送（纯出站，无入站）。",
    guideUrl: "/channels/email.html",
    order: 5,
    enabled: true,
  },
];

export function listChannelConfigs(): ChannelCardConfig[] {
  return [...CHANNEL_CONFIGS].sort((a, b) => a.order - b.order);
}

export function parseChannelStatus(raw: unknown): ChannelStatusSnapshot {
  return {
    connected: field<boolean>(raw, "connected") ?? false,
    bindings: field<number>(raw, "bindings") ?? 0,
    platforms: field<string[]>(raw, "platforms") ?? [],
    weixinAccounts: field<number>(raw, "weixinAccounts", "weixin_accounts"),
    feishuAccounts: field<number>(raw, "feishuAccounts", "feishu_accounts"),
    wecomAccounts: field<number>(raw, "wecomAccounts", "wecom_accounts"),
    dingtalkAccounts: field<number>(raw, "dingtalkAccounts", "dingtalk_accounts"),
    emailConfigured: field<boolean>(raw, "emailConfigured", "email_configured"),
    emailBindings: field<number>(raw, "emailBindings", "email_bindings"),
  };
}

export function parseWeixinAccounts(raw: unknown): WeixinAccount[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((v) => ({
    accountId: field<string>(v, "accountId", "account_id") ?? "",
    userId: field<string>(v, "userId", "user_id"),
    baseUrl: field<string>(v, "baseUrl", "base_url"),
    savedAt: field<string>(v, "savedAt", "saved_at"),
    connected: field<boolean>(v, "connected") ?? false,
  }));
}

export function parseFeishuAccounts(raw: unknown): FeishuAccount[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((v) => ({
    accountId: field<string>(v, "accountId", "account_id") ?? "",
    appId: field<string>(v, "appId", "app_id"),
    connected: field<boolean>(v, "connected") ?? false,
  }));
}

export function parseWecomAccounts(raw: unknown): WecomAccount[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((v) => ({
    accountId: field<string>(v, "accountId", "account_id") ?? "",
    botId: field<string>(v, "botId", "bot_id"),
    connected: field<boolean>(v, "connected") ?? false,
  }));
}

export function parseDingtalkAccounts(raw: unknown): DingtalkAccount[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((v) => ({
    accountId: field<string>(v, "accountId", "account_id") ?? "",
    clientId: field<string>(v, "clientId", "client_id"),
    connected: field<boolean>(v, "connected") ?? false,
  }));
}

export function parseEmailSmtpConfig(raw: unknown): EmailSmtpConfig {
  return {
    host: field<string>(raw, "host") ?? "",
    port: field<number>(raw, "port") ?? 587,
    secure: field<boolean>(raw, "secure") ?? false,
    userMasked: field<string>(raw, "userMasked", "user_masked") ?? "",
    fromName: field<string>(raw, "fromName", "from_name"),
    configured: field<boolean>(raw, "configured") ?? false,
  };
}

export function parseEmailBinding(raw: unknown): EmailBinding | null {
  if (!raw || typeof raw !== "object") return null;
  const email = field<string>(raw, "email") ?? "";
  if (!email) return null;
  return { email, verifiedAt: field<number>(raw, "verifiedAt", "verified_at") ?? 0 };
}

export function parseChannelBindings(raw: unknown): ChannelBinding[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((v) => ({
    chatId: field<string>(v, "chatId", "chat_id") ?? "",
    platform: field<string>(v, "platform"),
    threadId: field<string>(v, "threadId", "thread_id"),
    model: field<string>(v, "model"),
    cwd: field<string>(v, "cwd"),
    allowedUserIds: field<string[]>(v, "allowedUserIds", "allowed_user_ids"),
    updatedAtMs: field<number>(v, "updatedAtMs", "updated_at_ms"),
  }));
}
