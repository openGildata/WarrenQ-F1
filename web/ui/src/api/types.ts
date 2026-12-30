// Shared frontend types. Backend source of truth:
// - Thread { id, preview, name, cwd, updated_at, ... } @ thread_data.rs:204 (cwd:264)
// - ThreadListParams.cwd filter @ thread.rs:1462
// - SkillsListParams @ plugin.rs:21, Mcp ListMcpServerStatusParams @ mcp.rs:50

import type { ThreadReadState } from "../codex-protocol/v2/ThreadReadState";

export interface Workspace {
  id: string;
  name: string;
  /** Absolute dir. Equals backend thread.cwd for filtering/creating threads. */
  cwd: string;
  created_at?: number;
}

export type ConversationStatus = "running" | "pending" | "succeeded" | "failed" | "stopped";
export type ConversationRuntimeStatus = "running" | "pending" | "failed" | "idle" | "notLoaded";

export interface ConversationTurnSummary {
  id: string;
  status: ConversationStatus;
  completedAt: number | null;
}

export interface ThreadItem {
  id: string;
  preview: string;
  name?: string | null;
  cwd: string;
  updated_at: number;
  /**
   * Last task activity time (ms): advances on turn start/complete only,
   * never on `thread/resume`. This is the list display/sort time.
   * Falls back to `updated_at` when the server omits `recencyAt`.
   */
  recency_at: number;
  runtimeStatus?: ConversationRuntimeStatus;
  /** Monotonic time when the list request for this runtime snapshot started. */
  runtimeObservedAt?: number;
  readState?: ThreadReadState;
  /** Current configured model slug (`thread/list` Thread.model). */
  model?: string | null;
  model_provider?: string;
  /** `thread/list` Thread.threadSource（`cron` = 定时任务创建的线程；其余多为 null）。 */
  threadSource?: string | null;
  /** Optimistic local entry not yet returned by the server list. */
  pending?: boolean;
}

/** List display/sort time: recency (last task activity), never resume time. */
export function threadRecencyAt(t: Pick<ThreadItem, "recency_at" | "updated_at">): number {
  return t.recency_at ?? t.updated_at;
}

export interface ModelItem {
  /** Server preset id (`gildata/<slug>` for gildata, `<provider>/<model>` for custom). */
  id: string;
  /** Slug used by thread/start + thread/settings/update (bare, no provider prefix). */
  model: string;
  /** Provider to send as thread/start model_provider (`gildata`/custom id or undefined for default). */
  provider?: string;
  displayName: string;
  isDefault: boolean;
  hidden: boolean;
}

export interface SkillItem {
  name: string;
  /** SKILL interface.displayName（展示名；无则回退 name）。 */
  displayName?: string;
  description?: string;
  /** SKILL.md shortDescription（摘要；无则回退 description）。 */
  shortDescription?: string;
  scope?: string;
  /** SKILL.md path from skills/list (skill chip / structured input). */
  path?: string;
  enabled?: boolean;
  pluginId?: string | null;
}

export interface McpServerItem {
  name: string;
  runtime_status?: string | null;
  auth_status?: string;
  tools_count?: number;
}

/** home 壳内子页：`#/home`（index）+ `#/home/<sub>`。`personal/login` 已独立为顶级路由，不在此。 */
export type RightView = "home" | "chat" | "skills" | "expert" | "cron" | "mcp" | "settings";

/** Server->client approval request awaiting a user decision. */
export interface ServerApproval {
  id: string | number;
  method: string;
  params: unknown;
}

/**
 * Read a wire field that is camelCase upstream (`threadId`) but was
 * historically also accepted/assumed snake_case (`thread_id`).
 * Prefers camelCase, falls back to snake_case.
 */
export function field<T = unknown>(o: unknown, camel: string, snake?: string): T | undefined {
  if (!o || typeof o !== "object") return undefined;
  const r = o as Record<string, unknown>;
  if (camel in r) return r[camel] as T;
  if (snake && snake in r) return r[snake] as T;
  return undefined;
}

export function strField(o: unknown, camel: string, snake?: string): string | undefined {
  const v = field(o, camel, snake);
  return typeof v === "string" ? v : undefined;
}

export function numField(o: unknown, camel: string, snake?: string): number | undefined {
  const v = field(o, camel, snake);
  return typeof v === "number" ? v : undefined;
}

export function conversationRuntimeStatus(status: unknown): ConversationRuntimeStatus | undefined {
  switch (strField(status, "type")) {
    case "active": {
      const flags = field(status, "activeFlags", "active_flags");
      return Array.isArray(flags) &&
        (flags.includes("waitingOnApproval") || flags.includes("waitingOnUserInput"))
        ? "pending"
        : "running";
    }
    case "systemError": return "failed";
    case "idle": return "idle";
    case "notLoaded": return "notLoaded";
  }
}

export function conversationTurnStatus(turn: unknown): ConversationStatus | undefined {
  switch (strField(turn, "status")) {
    case "inProgress": return "running";
    case "completed": return "succeeded";
    case "failed": return "failed";
    case "interrupted": return field(turn, "error") ? "failed" : "stopped";
  }
}

export function conversationReadState(value: unknown): ThreadReadState | undefined {
  const revision = strField(value, "revision");
  if (!revision) return undefined;

  const firstUnread = field(value, "firstUnread", "first_unread");
  if (firstUnread === null) return { revision, firstUnread: null };
  if (strField(firstUnread, "type") === "threadStart") {
    return { revision, firstUnread: { type: "threadStart" } };
  }
  const turnId = strField(firstUnread, "turnId", "turn_id");
  if (turnId && strField(firstUnread, "type") === "turn") {
    return { revision, firstUnread: { type: "turn", turnId } };
  }
}

/**
 * app-server WebSocket URL（小Q）。
 * - `VITE_XIAOQ_WS_URL` wins when set (direct-connect debug,
 *   compatible with legacy `VITE_CODEX_WS_URL`).
 * - Default is same-origin `/rpc`, i.e. the `web/server` reverse-proxy
 *   on the page's own host:port (no CORS, no Origin rejection).
 */
export function defaultWsUrl(): string {
  const envMap = (import.meta as unknown as { env: Record<string, string | undefined> }).env;
  const env = envMap?.VITE_XIAOQ_WS_URL ?? envMap?.VITE_CODEX_WS_URL;
  if (env) return env;
  const proto = window.location.protocol === "https:" ? "wss" : "ws";
  return `${proto}://${window.location.host}/rpc`;
}

export const XIAOQ_WS_URL = defaultWsUrl();
