// 渠道绑定 REST（统一IO requestJson，同源 /api/* + token自动注入 + 401劫持）。
// 后端：web/server/src/handlers/channels.rs（GET /api/channels/status|bindings，POST /api/channels/webhook/{platform}）。
import { requestJson } from "../../shared/lib/io";
import { parseChannelBindings, parseChannelStatus, parseDingtalkAccounts, parseEmailBinding, parseEmailSmtpConfig, parseFeishuAccounts, parseWecomAccounts, parseWeixinAccounts } from "./types";
import type {
  ChannelBinding,
  ChannelKind,
  ChannelStatusSnapshot,
  DingtalkAccount,
  EmailBinding,
  EmailSmtpConfig,
  FeishuAccount,
  WecomAccount,
  WeixinAccount,
  WeixinQrPoll,
} from "./types";

export async function fetchChannelStatus(): Promise<ChannelStatusSnapshot> {
  const body = await requestJson<unknown>("GET", "/api/channels/status");
  return parseChannelStatus(body);
}

export async function fetchChannelBindings(): Promise<ChannelBinding[]> {
  const body = await requestJson<unknown>("GET", "/api/channels/bindings");
  return parseChannelBindings(body);
}

export interface WebhookReply {
  ok: boolean;
  reply?: string;
  deduplicated?: boolean;
  challenge?: string;
}

/** 入站调试：telegram 本期禁用，前端直接拦，不发请求。 */
export async function postChannelWebhook(
  platform: ChannelKind | string,
  body: Record<string, unknown>,
): Promise<WebhookReply> {
  if (platform === "telegram") throw new Error("unsupported platform: telegram is disabled in this build");
  const data = await requestJson<{ ok?: boolean; reply?: string; deduplicated?: boolean; challenge?: string }>(
    "POST",
    `/api/channels/webhook/${encodeURIComponent(platform)}`,
    body,
  );
  return { ok: data.ok ?? true, reply: data.reply, deduplicated: data.deduplicated, challenge: data.challenge };
}

/** 单绑定（含 cwd），无绑定时抛错（调用方 catch 显示）。 */
export async function fetchChannelBinding(chatId: string): Promise<ChannelBinding> {
  const data = await requestJson<ChannelBinding>(
    "GET",
    `/api/channels/bindings/${encodeURIComponent(chatId)}`,
  );
  return data;
}

/** 绑定工作区写入：cwd 为空=清空回默认，需绝对路径。 */
export async function updateChannelBindingCwd(chatId: string, cwd: string): Promise<ChannelBinding> {
  const data = await requestJson<ChannelBinding>(
    "PUT",
    `/api/channels/bindings/${encodeURIComponent(chatId)}/cwd`,
    { cwd },
  );
  return data;
}

/** 微信扫码：取码建会话。 */
export async function fetchWeixinQrStart(): Promise<{ sessionKey: string; qrcodeUrl: string; message?: string }> {
  const data = await requestJson<{ sessionKey?: string; qrcodeUrl?: string; message?: string }>(
    "POST",
    "/api/channels/weixin/qrcode",
  );
  return { sessionKey: data.sessionKey ?? "", qrcodeUrl: data.qrcodeUrl ?? "", message: data.message };
}

/** 微信扫码：单次轮询（前端串行调用，约 35s 长轮询，超时放宽到 45s）。 */
export async function fetchWeixinQrPoll(sessionKey: string): Promise<WeixinQrPoll> {
  return requestJson<WeixinQrPoll>(
    "GET",
    `/api/channels/weixin/qrcode/${encodeURIComponent(sessionKey)}`,
    undefined,
    { timeoutMs: 45_000 },
  );
}

/** 微信扫码：提交手机端配对数字。 */
export async function postWeixinQrVerify(sessionKey: string, code: string): Promise<void> {
  await requestJson<void>("POST", `/api/channels/weixin/qrcode/${encodeURIComponent(sessionKey)}/verify`, { code });
}

/** 微信账号列表（无 token）。 */
export async function fetchWeixinAccounts(): Promise<WeixinAccount[]> {
  const body = await requestJson<unknown>("GET", "/api/channels/weixin/accounts");
  return parseWeixinAccounts(body);
}

/** 微信解绑（轮询自停）。 */
export async function deleteWeixinAccount(accountId: string): Promise<void> {
  await requestJson<void>("DELETE", `/api/channels/weixin/accounts/${encodeURIComponent(accountId)}`);
}

/** 飞书账号列表（无 secret）。 */
export async function fetchFeishuAccounts(): Promise<FeishuAccount[]> {
  const body = await requestJson<unknown>("GET", "/api/channels/feishu/accounts");
  return parseFeishuAccounts(body);
}

/** 飞书注册：直调 tenant_access_token 校验后落盘并起 WS。 */
export async function postFeishuAccount(appId: string, appSecret: string): Promise<FeishuAccount> {
  const data = await requestJson<{ accountId?: string; appId?: string; connected?: boolean }>(
    "POST",
    "/api/channels/feishu/accounts",
    { appId, appSecret },
  );
  return { accountId: data.accountId ?? appId, appId: data.appId ?? appId, connected: data.connected ?? true };
}

/** 飞书解绑（WS 自停）。 */
export async function deleteFeishuAccount(accountId: string): Promise<void> {
  await requestJson<void>("DELETE", `/api/channels/feishu/accounts/${encodeURIComponent(accountId)}`);
}

/** 企微账号列表（无 secret）。 */
export async function fetchWecomAccounts(): Promise<WecomAccount[]> {
  const body = await requestJson<unknown>("GET", "/api/channels/wecom/accounts");
  return parseWecomAccounts(body);
}

/** 企微注册：WS 握手校验 botId/secret 后落盘并起 WS。 */
export async function postWecomAccount(botId: string, secret: string): Promise<WecomAccount> {
  const data = await requestJson<{ accountId?: string; botId?: string; connected?: boolean }>(
    "POST",
    "/api/channels/wecom/accounts",
    { botId, secret },
  );
  return { accountId: data.accountId ?? botId, botId: data.botId ?? botId, connected: data.connected ?? true };
}

/** 企微解绑（WS 自停）。 */
export async function deleteWecomAccount(accountId: string): Promise<void> {
  await requestJson<void>("DELETE", `/api/channels/wecom/accounts/${encodeURIComponent(accountId)}`);
}

/** 钉钉账号列表（无 secret）。 */
export async function fetchDingtalkAccounts(): Promise<DingtalkAccount[]> {
  const body = await requestJson<unknown>("GET", "/api/channels/dingtalk/accounts");
  return parseDingtalkAccounts(body);
}

/** 钉钉注册：直调 accessToken 校验后落盘并起 Stream。 */
export async function postDingtalkAccount(clientId: string, clientSecret: string): Promise<DingtalkAccount> {
  const data = await requestJson<{ accountId?: string; clientId?: string; connected?: boolean }>(
    "POST",
    "/api/channels/dingtalk/accounts",
    { clientId, clientSecret },
  );
  return { accountId: data.accountId ?? clientId, clientId: data.clientId ?? clientId, connected: data.connected ?? true };
}

/** 钉钉解绑（Stream 自停）。 */
export async function deleteDingtalkAccount(accountId: string): Promise<void> {
  await requestJson<void>("DELETE", `/api/channels/dingtalk/accounts/${encodeURIComponent(accountId)}`);
}

/** 邮箱 SMTP 公开配置（无密码）。 */
export async function fetchEmailConfig(): Promise<EmailSmtpConfig> {
  const body = await requestJson<unknown>("GET", "/api/channels/email/config");
  return parseEmailSmtpConfig(body);
}

export interface EmailSmtpForm {
  host: string;
  port: number;
  secure: boolean;
  user: string;
  pass: string;
  fromName?: string;
}

/** 邮箱 SMTP 配置：连通校验后落盘。 */
export async function postEmailConfig(form: EmailSmtpForm): Promise<EmailSmtpConfig> {
  const body = await requestJson<unknown>("POST", "/api/channels/email/config", { ...form });
  return parseEmailSmtpConfig(body);
}

/** 已验证收件邮箱（未绑定时抛错，调用方 catch 显示）。 */
export async function fetchEmailBinding(): Promise<EmailBinding | null> {
  try {
    const body = await requestJson<unknown>("GET", "/api/channels/email/binding");
    return parseEmailBinding(body);
  } catch {
    return null;
  }
}

/** 发邮箱验证码（SMTP 必须已配）。 */
export async function postEmailCode(email: string): Promise<void> {
  await requestJson<void>("POST", "/api/channels/email/code", { email });
}

/** 校验验证码并绑定（覆盖式单条）。 */
export async function postEmailVerify(email: string, code: string): Promise<EmailBinding | null> {
  const body = await requestJson<unknown>("POST", "/api/channels/email/verify", { email, code });
  return parseEmailBinding(body);
}

/** 解绑收件邮箱。 */
export async function deleteEmailBinding(): Promise<void> {
  await requestJson<void>("DELETE", "/api/channels/email/binding");
}
