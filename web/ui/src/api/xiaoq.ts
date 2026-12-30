// High-level 小Q data access with graceful mock fallback.
// When app-server WS is unreachable (e.g. only web/server running),
// UI still renders with local mock threads so layout can be developed.
//
// Wire note: the protocol is camelCase on the wire (see src/codex-protocol,
// generated from Rust `#[serde(rename_all = "camelCase")]`). Always read
// multi-word fields via `field(o, "camelCase", "snake_case")`.

import { getWsClient } from "./ws-client";
import { requestJson } from "../shared/lib/io";
import type { ConversationTurnSummary, McpServerItem, ModelItem, SkillItem, ThreadItem } from "./types";
import { XIAOQ_WS_URL, conversationReadState, conversationRuntimeStatus, conversationTurnStatus, field, numField, strField } from "./types";
import type { ThreadReadState } from "../codex-protocol/v2/ThreadReadState";
import { stripComposerTags } from "../shared/lib/composerTags";

export async function ensureConnected(): Promise<boolean> {
  try {
    const c = getWsClient(XIAOQ_WS_URL);
    // 已握手直接放行；`initialize()` 自身幂等（并发去重），不要在外层再判 connected，
    // 否则首屏多个并发调用会各自发一次握手，被 app-server 以 "Already initialized" 拒绝。
    if (!c.handshaken) {
      if (!c.connected) await c.connect();
      await c.initialize();
    }
    return true;
  } catch {
    return false;
  }
}

function toThreadItem(t: unknown, fallbackCwd: string, runtimeObservedAt?: number, readStates?: unknown): ThreadItem {
  const id = strField(t, "id") ?? "";
  const updatedSecs =
    numField(t, "updatedAt", "updated_at") ?? numField(t, "createdAt", "created_at");
  // List time is recency (last turn start/complete), not updated_at (any rollout
  // write, incl. the settings checkpoint appended by thread/resume on open).
  const recencySecs = numField(t, "recencyAt", "recency_at") ?? updatedSecs;
  const nowSecs = Date.now() / 1000;
  return {
    id,
    preview: stripComposerTags(
      strField(t, "preview") || strField(t, "name") || id.slice(0, 8),
    ),
    name: strField(t, "name") ?? null,
    cwd: strField(t, "cwd") ?? fallbackCwd,
    updated_at: (updatedSecs ?? nowSecs) * 1000,
    recency_at: (recencySecs ?? updatedSecs ?? nowSecs) * 1000,
    runtimeStatus: conversationRuntimeStatus(field(t, "status")),
    runtimeObservedAt,
    readState: conversationReadState(field(readStates, id)),
    model: strField(t, "model") ?? null,
    model_provider: strField(t, "modelProvider", "model_provider"),
    // `threadSource` 是可选分类（`cron` = 定时任务建的线程），缺省为 null。
    threadSource: strField(t, "threadSource", "thread_source"),
  };
}

export async function fetchThreads(cwd: string): Promise<{ items: ThreadItem[]; live: boolean }> {
  const ok = await ensureConnected();
  if (ok) {
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      const observedAt = performance.now();
      const res = await c.threadList(cwd);
      const readStates = field(res, "readStates", "read_states");
      const items = (res.data ?? []).map((t) =>
        toThreadItem(t, cwd, observedAt, readStates),
      );
      return { items, live: true };
    } catch {
      // fall through to mock
    }
  }
  return {
    live: false,
    items: [
      { id: "mock-1", preview: `mock: ${cwd} 的对话 1`, cwd, updated_at: Date.now(), recency_at: Date.now() },
      { id: "mock-2", preview: `mock: ${cwd} 的对话 2`, cwd, updated_at: Date.now() - 3600_000, recency_at: Date.now() - 3600_000 },
    ],
  };
}

/** 全量拉取（不传 cwd），供渠道 Tab 按绑定 threadId 求交；失败返回空（不污染 mock）。 */
export async function fetchAllThreads(limit = 100): Promise<ThreadItem[]> {
  const ok = await ensureConnected();
  if (!ok) return [];
  try {
    const c = getWsClient(XIAOQ_WS_URL);
    const observedAt = performance.now();
    const res = await c.threadListAll(limit);
    const readStates = field(res, "readStates", "read_states");
    const items = (res.data ?? []).map((t) =>
      toThreadItem(t, "", observedAt, readStates),
    );
    return items;
  } catch {
    return [];
  }
}

/** The list already holds the runtime state. Read only the latest turn for its outcome. */
export async function readLatestConversationTurn(threadId: string): Promise<ConversationTurnSummary | null> {
  const result = await getWsClient(XIAOQ_WS_URL).request("thread/turns/list", {
    threadId,
    limit: 1,
    itemsView: "notLoaded",
  }, 10_000);
  const turn = field<unknown[]>(result, "data")?.[0];
  const id = strField(turn, "id");
  const status = conversationTurnStatus(turn);
  if (!id || !status) return null;
  const completedAt = numField(turn, "completedAt", "completed_at");
  return { id, status, completedAt: completedAt == null ? null : completedAt * 1_000 };
}

export interface ThreadStartOptions {
  model?: string | null;
  modelProvider?: string | null;
  sandbox?: string | null;
  approvalPolicy?: string | null;
  effort?: string | null;
}

export async function startThread(
  cwd: string,
  model?: string | null,
  opts?: ThreadStartOptions,
): Promise<{ id: string; live: boolean; thread?: Partial<ThreadItem> }> {
  const ok = await ensureConnected();
  if (ok) {
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      // Picker values may be namespaced (`gildata/<slug>`); split provider here
      // so callers can pass preferredModel through untouched.
      const rawModel = opts?.model ?? model ?? undefined;
      const split = splitModelRef(rawModel ?? undefined);
      const merged: ThreadStartOptions = {
        model: split.model ?? rawModel ?? undefined,
        modelProvider: opts?.modelProvider ?? split.provider ?? undefined,
        sandbox: opts?.sandbox ?? undefined,
        approvalPolicy: opts?.approvalPolicy ?? undefined,
        effort: opts?.effort ?? undefined,
      };
      const res = (await c.threadStart(cwd, {
        model: merged.model ?? undefined,
        modelProvider: merged.modelProvider ?? undefined,
        sandbox: merged.sandbox ?? undefined,
        approvalPolicy: merged.approvalPolicy ?? undefined,
        effort: merged.effort ?? undefined,
      })) as { thread: unknown };
      const t = toThreadItem(res.thread, cwd);
      return {
        id: t.id,
        live: true,
        thread: {
          preview: t.preview || "新对话",
          cwd: t.cwd,
          model: t.model ?? merged.model ?? null,
          updated_at: t.updated_at,
          recency_at: t.recency_at,
        },
      };
    } catch {
      // fall through
    }
  }
  return { id: `local-${Date.now()}`, live: false };
}

/** Map a UI sandbox mode to the wire `SandboxPolicy` tagged enum
 * (`permissions.rs`: `{type:"workspaceWrite"|"readOnly"|"dangerFullAccess"}`).
 * The old `{mode:...}` shape is rejected by the server. */
export function sandboxPolicyForMode(mode: string | null | undefined): unknown {
  switch ((mode ?? "").trim()) {
    case "read-only":
      return { type: "readOnly" };
    case "danger-full-access":
      return { type: "dangerFullAccess" };
    case "workspace-write":
    case "":
      return { type: "workspaceWrite" };
    default:
      return { type: "workspaceWrite" };
  }
}

/** 单一权限等级预设（前端中文下拉，实际透传 sandbox + approvalPolicy 两个参数）。 */
export type PermissionPresetId = "standard" | "auto";

export interface PermissionPreset {
  id: PermissionPresetId;
  /** 中文标题（下拉 label）。 */
  label: string;
  /** hover 详情（下拉 description + hover）。 */
  description: string;
  /** 右侧小字（映射关系/推荐标记）。 */
  meta: string;
  /** `thread/start` 用的 sandbox 字符串。 */
  sandbox: string;
  /** 透传的审批策略。 */
  approvalPolicy: string;
}

export const PERMISSION_PRESETS: PermissionPreset[] = [
  {
    id: "standard",
    label: "工作区信任",
    description: "工作区内读写文件、运行命令直接放行，越界操作才弹窗确认。",
    meta: "",
    sandbox: "workspace-write",
    approvalPolicy: "on-request",
  },
  {
    id: "auto",
    label: "自动审批",
    description: "在工作区信任基础上自动放行非高危操作，只有高危操作才弹窗确认。",
    meta: "",
    sandbox: "workspace-write",
    approvalPolicy: "on-request",
  },
];

export function permissionPresetById(id: string | null | undefined): PermissionPreset {
  return PERMISSION_PRESETS.find((p) => p.id === id) ?? PERMISSION_PRESETS[0];
}

/** 预设 → `thread/start` 参数（sandbox 字符串 + approvalPolicy）。 */
export function presetToThreadStart(id: string | null | undefined): {
  sandbox: string;
  approvalPolicy: string;
} {
  const p = permissionPresetById(id);
  return { sandbox: p.sandbox, approvalPolicy: p.approvalPolicy };
}

/** 预设 → `thread/settings/update` 参数（sandboxPolicy 对象 + approvalPolicy）。 */
export function presetToSettingsUpdate(id: string | null | undefined): {
  sandboxPolicy: unknown;
  approvalPolicy: string;
} {
  const p = permissionPresetById(id);
  return { sandboxPolicy: sandboxPolicyForMode(p.sandbox), approvalPolicy: p.approvalPolicy };
}

/** 旧双字段迁移到预设（兜底用，找不到回 standard）。 */
export function legacyToPresetId(
  sandbox: string | null | undefined,
  approvalPolicy: string | null | undefined,
): PermissionPresetId {
  const s = (sandbox ?? "").trim();
  const a = (approvalPolicy ?? "").trim();
  const hit = PERMISSION_PRESETS.find((p) => p.sandbox === s && p.approvalPolicy === a);
  return hit ? hit.id : "standard";
}

/** Full thread settings update for subsequent turns. */
export async function setThreadSettings(
  threadId: string,
  settings: {
    model?: string | null;
    sandboxPolicy?: unknown;
    approvalPolicy?: unknown;
    effort?: string | null;
  },
): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接（完整版要求 live 后端，见 web-dev.bat）");
  await getWsClient(XIAOQ_WS_URL).threadSettingsUpdate(threadId, settings);
}

/** Switch a thread's model for subsequent turns (`thread/settings/update`). */
export async function setThreadModel(threadId: string, model: string): Promise<void> {
  await setThreadSettings(threadId, { model });
}

export async function fetchRequirements(): Promise<{ data: Record<string, unknown>; live: boolean }> {
  const ok = await ensureConnected();
  if (!ok) return { data: {}, live: false };
  try {
    const res = (await getWsClient(XIAOQ_WS_URL).configRequirements()) as Record<string, unknown>;
    const inner = field<Record<string, unknown>>(res, "data") ?? res;
    return { data: inner, live: true };
  } catch {
    return { data: {}, live: false };
  }
}

export async function fetchSkills(
  cwd: string,
  forceReload = false,
): Promise<{ items: SkillItem[]; live: boolean }> {
  const ok = await ensureConnected();
  if (ok) {
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      // skills/list → {data: [{cwd, skills: SkillMetadata[], errors}]}.
      const res = (await c.request("skills/list", {
        // cwd 为空（未选工具区）时不传，app-server 回落到进程默认 cwd；
        // 技能广场只关心 enabled 状态，全局技能配置与 cwd 无关。
        cwds: cwd.trim() ? [cwd] : [],
        forceReload,
      })) as {
        data?: {
          skills?: {
            name?: unknown;
            description?: unknown;
            shortDescription?: unknown;
            short_description?: unknown;
            interface?: unknown;
            scope?: unknown;
            path?: unknown;
            enabled?: unknown;
            pluginId?: unknown;
            plugin_id?: unknown;
          }[];
        }[];
      };
      const items: SkillItem[] = (res.data ?? []).flatMap((e) =>
        (e.skills ?? []).map((s) => {
          const iface =
            field<Record<string, unknown>>(s, "interface") ?? undefined;
          const displayName =
            (iface ? strField(iface, "displayName", "display_name") : undefined) ??
            undefined;
          return {
            name: typeof s.name === "string" ? s.name : "unknown",
            ...(displayName ? { displayName } : {}),
            description: typeof s.description === "string" ? s.description : undefined,
            shortDescription:
              strField(s, "shortDescription", "short_description") ?? undefined,
            scope: typeof s.scope === "string" ? s.scope : undefined,
            path: typeof s.path === "string" ? s.path : undefined,
            enabled: typeof s.enabled === "boolean" ? s.enabled : undefined,
            pluginId: strField(s, "pluginId", "plugin_id") ?? undefined,
          };
        }),
      );
      return { items, live: true };
    } catch {
      // fall through
    }
  }
  return { live: false, items: [{ name: "mock-skill", description: "未连接 app-server，示例数据" }] };
}

/** 技能启用/禁用写 config（app-server `skills/config/write`）。 */
export async function setSkillEnabled(params: {
  path?: string;
  name?: string;
  enabled: boolean;
}): Promise<void> {
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接，无法切换技能开关");
  const path = params.path?.trim();
  const name = params.name?.trim();
  if (!path && !name) throw new Error("缺少技能 path/name");
  await getWsClient(XIAOQ_WS_URL).request("skills/config/write", {
    ...(path ? { path } : { name }),
    enabled: params.enabled,
  });
}

export async function archiveThread(threadId: string): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  await getWsClient(XIAOQ_WS_URL).threadArchive(threadId);
}

export async function unarchiveThread(threadId: string): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  await getWsClient(XIAOQ_WS_URL).threadUnarchive(threadId);
}

export async function renameThread(threadId: string, name: string): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  await getWsClient(XIAOQ_WS_URL).threadSetName(threadId, name);
}

export async function forkThread(threadId: string, turnId?: string): Promise<string | null> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return null;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  const res = (await getWsClient(XIAOQ_WS_URL).threadFork(threadId, turnId)) as {
    thread?: { id?: unknown };
  };
  const id = res?.thread?.id;
  return typeof id === "string" ? id : null;
}

export async function compactThread(threadId: string): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  await getWsClient(XIAOQ_WS_URL).threadCompact(threadId);
}

export async function deleteThread(threadId: string): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  const ok = await ensureConnected();
  if (!ok) throw new Error("app-server 未连接");
  await getWsClient(XIAOQ_WS_URL).threadDelete(threadId);
}

/**
 * 首问超阈值时让服务端用当前模型生成标题（`POST /api/threads/{id}/title`）。
 *
 * fire-and-forget：失败/跳过都吞掉，标题回落 `preview`（首问原文）。落库结果通过
 * `thread/name/updated` 通知或下次 `thread/list` 刷新，本函数不返回标题。
 *
 * `text` 省略时服务端自己从 `thread/read` 的 `preview` 取首问原文，前端不必传。
 * `turnId`（触发轮 id）仅供服务端 gildata 追踪头与主对话对齐（`x-question-id` 等），可缺省。
 */
export async function requestThreadTitle(
  threadId: string,
  text?: string,
  turnId?: string,
): Promise<void> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return;
  try {
    const body: { text?: string; turnId?: string } = {};
    if (text) body.text = text;
    if (turnId) body.turnId = turnId;
    await requestJson<{ status?: string }>(
      "POST",
      `/api/threads/${encodeURIComponent(threadId)}/title`,
      body,
    );
  } catch {
    // 静默：标题是增强项，失败不影响对话。
  }
}

export interface HistoryTurn {
  id: string;
  status?: string;
  items?: Record<string, unknown>[];
  /** Unix 秒（`Turn.startedAt/completedAt`），老历史可为 null，用于 recent 按 mtime 分桶。 */
  startedAt?: number | null;
  completedAt?: number | null;
}

/** (Re)attach this connection for a thread's live events.
 * The server only pushes turn/item notifications to attached connections
 * (auto-attached at thread creation). Without this, turns run deaf:
 * no deltas, no turn/completed. Best-effort: false on failure. */
export async function resumeThread(threadId: string): Promise<boolean> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return false;
  try {
    const ok = await ensureConnected();
    if (!ok) return false;
    await getWsClient(XIAOQ_WS_URL).request("thread/resume", { threadId });
    return true;
  } catch {
    return false;
  }
}

/** Capture a receipt before loading the transcript that will acknowledge it. */
export async function readConversationReadState(threadId: string): Promise<ThreadReadState | undefined> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) return undefined;
  try {
    if (!await ensureConnected()) return undefined;
    const res = await getWsClient(XIAOQ_WS_URL).threadRead(threadId, false, 2_000);
    return conversationReadState(field(res, "readState", "read_state"));
  } catch {
    return undefined;
  }
}

export async function markConversationRead(threadId: string, revision: string): Promise<void> {
  const client = getWsClient(XIAOQ_WS_URL);
  if (!client.handshaken) return;
  try {
    await client.threadMarkRead(threadId, revision);
  } catch {
    // A conflict means newer content may not have been seen. The list will pick up the new receipt.
  }
}

/** Load persisted history for a thread (`thread/read`, includeTurns). */
export async function readThreadHistory(threadId: string): Promise<{ turns: HistoryTurn[]; live: boolean }> {
  if (threadId.startsWith("mock-") || threadId.startsWith("local-")) {
    return { turns: [], live: false };
  }
  const ok = await ensureConnected();
  if (!ok) return { turns: [], live: false };
  try {
    const res = await getWsClient(XIAOQ_WS_URL).threadRead(threadId);
    const thread = res.thread as { turns?: HistoryTurn[] };
    return { turns: thread.turns ?? [], live: true };
  } catch {
    return { turns: [], live: false };
  }
}

export async function fetchConfig(): Promise<{ data: Record<string, unknown>; live: boolean }> {
  const ok = await ensureConnected();
  if (!ok) return { data: {}, live: false };
  try {
    const res = (await getWsClient(XIAOQ_WS_URL).configRead()) as Record<string, unknown>;
    // config/read → {config, origins, layers?}; unwrap the effective config.
    const inner = field<Record<string, unknown>>(res, "config");
    return { data: inner ?? res, live: true };
  } catch {
    return { data: {}, live: false };
  }
}

export async function fetchModels(): Promise<{ items: ModelItem[]; live: boolean }> {
  const ok = await ensureConnected();
  if (!ok) return { items: [], live: false };
  try {
    const res = await getWsClient(XIAOQ_WS_URL).modelList();
    const data = field<unknown[]>(res, "data") ?? [];
    const items: ModelItem[] = data.map((m) => {
      const slug = strField(m, "model") ?? "";
      const id = strField(m, "id") ?? slug;
      // Provider routing: namespaced ids `<provider>/<slug>` (gildata/* + custom `deepseek/*` etc).
      const slash = id.indexOf("/");
      const provider = slash > 0 ? id.slice(0, slash) : undefined;
      return {
        id,
        model: slug,
        provider,
        displayName: strField(m, "displayName", "display_name") || slug,
        isDefault: field<boolean>(m, "isDefault", "is_default") ?? false,
        hidden: field<boolean>(m, "hidden") ?? false,
      };
    });
    // Merge custom providers from web/server (`/api/model-providers`):
    // `model/list` only returns the startup catalog (gildata shim), custom `deepseek/*`
    // never surfaces there. UI merges here so picker can select them; thread/start
    // sends explicit `modelProvider` so inference never falls back to openai default.
    try {
      const custom = await requestJson<{
        ok?: boolean;
        data?: { providers?: unknown[] };
        error?: string;
      }>("GET", "/api/model-providers");
      const rows = custom?.data?.providers ?? [];
      for (const row of rows) {
        const o = row as Record<string, unknown>;
        const pid = strField(o, "id") ?? "";
        const slug = strField(o, "model") ?? "";
        if (!pid || !slug) continue;
        const id = `${pid}/${slug}`;
        if (items.some((m) => m.id === id)) continue;
        const name = strField(o, "name") ?? pid;
        items.push({
          id,
          model: slug,
          provider: pid,
          displayName: name ? `${name} · ${slug}` : id,
          isDefault: false,
          hidden: false,
        });
      }
    } catch {
      // custom list unavailable: WS list alone still works
    }
    return { live: true, items };
  } catch {
    return { items: [], live: false };
  }
}

/** Split a picker value (`gildata/<slug>` or custom `<provider>/<model>` or bare slug). */
export function splitModelRef(ref: string | null | undefined): {
  provider?: string;
  model?: string;
} {
  const v = (ref ?? "").trim();
  if (!v) return {};
  const slash = v.indexOf("/");
  if (slash > 0) {
    const provider = v.slice(0, slash).trim();
    const bare = v.slice(slash + 1).trim();
    if (!provider || !bare) return {};
    return { provider, model: bare };
  }
  return { model: v };
}

/** Provider for a picker value (used by thread/start). */
export function providerForModelRef(ref: string | null | undefined): string | undefined {
  return splitModelRef(ref).provider;
}

export async function fetchMcp(): Promise<{ items: McpServerItem[]; live: boolean }> {
  const ok = await ensureConnected();
  if (ok) {
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      const res = (await c.request("mcpServerStatus/list", { detail: "toolsAndAuthOnly" })) as {
        data?: unknown[];
      };
      return {
        live: true,
        items: (res.data ?? []).map((s) => ({
          name: strField(s, "name") ?? "unknown",
          runtime_status: strField(s, "runtimeStatus", "runtime_status") ?? null,
          auth_status: strField(s, "authStatus", "auth_status"),
        })),
      };
    } catch {
      // fall through
    }
  }
  return { live: false, items: [{ name: "mock-mcp", runtime_status: "NotStarted" }] };
}
