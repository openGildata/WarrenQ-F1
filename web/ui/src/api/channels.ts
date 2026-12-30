// 渠道绑定表（同源 REST，见 web/server handlers/channels.rs）。
// 后端 `GET /api/channels/bindings` 直接返回 Binding[]（非 {data} 包裹）。
// Binding 线形为 camelCase（types.rs rename_all），读多词字段走 field()。
import { field, strField } from "./types";
import { requestJson } from "../shared/lib/io";

export interface ChannelBinding {
  chatId: string;
  threadId: string | null;
  /** 平台归属：feishu/lark/wecom/weixin/mock，老数据缺失为 null。 */
  platform?: string | null;
  cwd?: string | null;
  model?: string | null;
}

/** 渠道对话显示名唯一真相源（与后端 `ChannelKind::display_name` 同口径，无归属兜底 `小Q`）。 */
export function channelDisplayName(platform?: string | null): string {
  const p = (platform ?? "").trim().toLowerCase();
  if (p === "weixin" || p === "wechat") return "微信小Q";
  if (p === "feishu" || p === "lark") return "飞书小Q";
  if (p === "wecom") return "企微小Q";
  if (p === "dingtalk" || p === "ding" || p === "dd") return "钉钉小Q";
  if (p === "email") return "邮箱小Q";
  if (p === "mock") return "模拟小Q";
  return "小Q";
}

function toBinding(o: unknown): ChannelBinding | null {
  const chatId = strField(o, "chatId", "chat_id");
  if (!chatId) return null;
  return {
    chatId,
    threadId: strField(o, "threadId", "thread_id") ?? null,
    platform: strField(o, "platform") ?? null,
    cwd: strField(o, "cwd") ?? null,
    model: strField(o, "model") ?? null,
  };
}

/** 拉取绑定表；失败返回 []（不挡正常任务列表）。 */
export async function listChannelBindings(): Promise<ChannelBinding[]> {
  try {
    const body: unknown = await requestJson<unknown>("GET", "/api/channels/bindings");
    const arr = Array.isArray(body)
      ? body
      : (field<unknown>(body, "bindings") as unknown) ?? [];
    if (!Array.isArray(arr)) return [];
    const out: ChannelBinding[] = [];
    for (const o of arr) {
      const b = toBinding(o);
      if (b) out.push(b);
    }
    return out;
  } catch {
    return [];
  }
}

/** 绑定工作区写入：cwd 为空=清空回默认，需绝对路径。 */
export async function updateChannelBindingCwd(chatId: string, cwd: string): Promise<ChannelBinding | null> {
  try {
    const body: unknown = await requestJson<unknown>(
      "PUT",
      `/api/channels/bindings/${encodeURIComponent(chatId)}/cwd`,
      { cwd },
    );
    return toBinding(body);
  } catch {
    return null;
  }
}

/** threadId -> chatId（仅保留已绑定 threadId 的行）。 */
export function buildChannelMap(bindings: ChannelBinding[]): Record<string, string> {
  const map: Record<string, string> = {};
  for (const b of bindings) {
    if (b.threadId) map[b.threadId] = b.chatId;
  }
  return map;
}

/** threadId -> platform（仅保留已绑定 threadId 的行，老数据缺失为 null）。 */
export function buildChannelPlatformMap(bindings: ChannelBinding[]): Record<string, string | null> {
  const map: Record<string, string | null> = {};
  for (const b of bindings) {
    if (b.threadId) map[b.threadId] = b.platform ?? null;
  }
  return map;
}
