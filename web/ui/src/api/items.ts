// Render backend ThreadItem payloads into chat bubbles.
// Wire shape: tagged enum {type: "agentMessage"|"userMessage"|..., ...fields}
// (app-server-protocol ThreadItem). Shared by live stream + history hydration.
// 注意：userMessage 保留原始标签文本，展示层按元数据渲染块，strip 只在复制/预览/TTS 处做。
import {
  asShortText,
  getCollabCardTitle,
  getCoreCardTitle,
  getExtCardTitle,
  getFunctionCallText,
  getJyCardTitle,
  getJyQueryText,
  getSubActivityTitle,
  getThreadTypeTitle,
  isJyNamespace,
} from "./toolCardMap";

export interface SessionImage {
  src: string;
  alt?: string;
}

export interface SessionFile {
  path: string;
  kind?: string;
  status?: string | null;
}

interface CronConversationRun {
  trigger: "scheduled" | "test" | "manual" | "legacy";
  kind: "monitor" | "regular";
  startedAtMs?: number;
  question?: string;
}

export const MONITOR_RESULT_LABELS = {
  hit: "已触发监控条件",
  miss: "未触发监控条件",
  unknown: "无法判断是否触发",
};

export interface ChatMsg {
  key: string;
  /** 协议侧 item 主键（`ThreadItem.id`）；本地乐观气泡没有。历史/流去重依赖它。 */
  itemId?: string;
  /** 所属 turn（`HistoryTurn.id` / 实时 `turnId`），按轮产物归属用；本地乐观/sys 可空。 */
  turnId?: string;
  /** 气泡时间（毫秒）：历史取 `Turn.startedAt`、实时取 `turn/started` 起点、乐观取发送时刻；footer 展示用。 */
  atMs?: number;
  role: "user" | "agent" | "tool" | "thinking" | "sys";
  text: string;
  /** 调度指令留给模型，消息流展示本次运行的来源。 */
  cronRun?: CronConversationRun;
  monitorResult?: keyof typeof MONITOR_RESULT_LABELS;
  streaming?: boolean;
  /** Original ThreadItem.type (commandExecution, mcpToolCall, ...) for icon/style. */
  kind?: string;
  /** Short header shown in the bubble head (command, tool name, ...). */
  title?: string;
  /** Raw status string from backend (completed/failed/inProgress/...). */
  status?: string | null;
  /** Structured images for bubble direct render + session panel aggregation. */
  images?: SessionImage[];
  /** Structured files for session panel aggregation. */
  files?: SessionFile[];
  /**
   * 可钻取子线程 id（子代理运行过程查看入口）。
   * - `collabAgentToolCall`：`receiverThreadIds[0]`（spawn 时即新派生线程，见 core spawn.rs）；
   * - `subAgentActivity`：`agentThreadId`。
   * 有值即渲染「查看运行过程」按钮；无值（普通工具/老记录）不渲染任何多余 UI。
   */
  linkThreadId?: string;
  /** 钻取视图标题（协作工具卡的 agent path / prompt 摘要；缺省回退 `title`）。 */
  linkTitle?: string;
}

const IMAGE_EXT_RE = /\.(png|jpe?g|gif|webp|bmp|svg|ico|avif)$/i;

function isImagePathLike(p: string): boolean {
  return IMAGE_EXT_RE.test(p.trim());
}

function asNonEmptyString(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const t = v.trim();
  return t ? t : null;
}

function extractMarkdownImages(text: string): SessionImage[] {
  if (!text || !text.includes("![")) return [];
  const out: SessionImage[] = [];
  const re = /!\[[^\]]*\]\(\s*<?([^)\s]+)>?(?:\s+"[^"]*")?\s*\)/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const src = (m[1] ?? "").trim();
    if (src) out.push({ src });
    if (out.length >= 20) break;
  }
  return out;
}

/** agent 文本中的 markdown 文件链接兜底（含相对路径 `*.md`；图片已在 images 中，跳过）。 */
function extractMarkdownFileLinks(text: string): SessionFile[] {
  if (!text || !text.includes("](")) return [];
  const out: SessionFile[] = [];
  const re = /\[[^\]]*\]\(\s*<?([^)\s]+)>?(?:\s+"[^"]*")?\s*\)/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const raw = (m[1] ?? "").trim();
    if (!raw || raw.startsWith("#")) continue;
    if (raw.startsWith("http://") || raw.startsWith("https://")) continue;
    if (raw.startsWith("data:") || raw.startsWith("blob:")) continue;
    // 图片链接已在 images 中聚合，这里只收非图片。
    if (isImagePathLike(raw)) continue;
    // 绝对路径 / 相对路径（`report.md`、`./a/b.md`）都收，面板侧再按 cwd 解析为绝对路径。
    if (/^[a-zA-Z]:[\\/]/.test(raw) || raw.startsWith("/") || raw.startsWith("\\\\")) {
      out.push({ path: raw, kind: "link" });
    } else if (/^[^:*?"<>|\s]+\.[a-z0-9]{1,10}$/i.test(raw) && !raw.includes("://")) {
      out.push({ path: raw, kind: "link" });
    }
    if (out.length >= 20) break;
  }
  return out;
}

function extractUserContentArtifacts(content: unknown): { images: SessionImage[]; files: SessionFile[] } {
  const images: SessionImage[] = [];
  const files: SessionFile[] = [];
  if (!Array.isArray(content)) return { images, files };
  for (const c of content) {
    const o = (c ?? {}) as Record<string, unknown>;
    const type = typeof o.type === "string" ? o.type : "";
    if (type === "image") {
      const url = asNonEmptyString(o.url ?? o.imageUrl);
      if (url) images.push({ src: url });
      // `fileId` 需经 attachment-store resolve，当前无直链口径，先忽略。
    } else if (type === "localImage") {
      const p = asNonEmptyString(o.path);
      if (p) images.push({ src: p });
    } else if (type === "mention") {
      const p = asNonEmptyString(o.path);
      const name = asNonEmptyString(o.name);
      if (p) {
        files.push({ path: p, kind: "mention" });
        if (isImagePathLike(p)) images.push({ src: p, alt: name ?? undefined });
      }
    } else if (type === "skill") {
      const p = asNonEmptyString(o.path);
      if (p) files.push({ path: p, kind: "skill" });
    } else if (type === "localAudio") {
      const p = asNonEmptyString(o.path);
      if (p) files.push({ path: p, kind: "audio" });
    }
    if (images.length + files.length >= 40) break;
  }
  return { images, files };
}

function extractDynamicImages(contentItems: unknown): SessionImage[] {
  if (!Array.isArray(contentItems)) return [];
  const out: SessionImage[] = [];
  for (const c of contentItems) {
    const o = (c ?? {}) as Record<string, unknown>;
    const url = asNonEmptyString(o.imageUrl ?? o.image_url);
    if (url) out.push({ src: url });
    if (out.length >= 20) break;
  }
  return out;
}

function fileChangeKindLabel(kind: unknown): string | undefined {
  if (typeof kind === "string") return kind;
  if (kind && typeof kind === "object") {
    const o = kind as Record<string, unknown>;
    if (typeof o.type === "string") return o.type;
    // `PatchChangeKind` 可能是 `{type:"update", movePath?...}` 或裸字符串枚举。
    const keys = Object.keys(o);
    if (keys.length === 1 && typeof keys[0] === "string") return keys[0];
  }
  return undefined;
}

function str(v: unknown, max = 4000): string {
  if (typeof v === "string") return v.length > max ? v.slice(0, max) + "…" : v;
  if (v == null) return "";
  try {
    const s = JSON.stringify(v);
    return s.length > max ? s.slice(0, max) + "…" : s;
  } catch {
    return String(v);
  }
}

/** 最终回复/计划正文不截断：string 原样返回，非 string 走 str() 兜底。 */
function fullText(v: unknown): string {
  return typeof v === "string" ? v : str(v);
}

function userContentText(content: unknown): string {
  if (!Array.isArray(content)) return "";
  return content
    .map((c) => {
      const o = c as Record<string, unknown>;
      if (typeof o?.text === "string") return o.text as string;
      if (o?.type === "text" && typeof o.text === "string") return o.text;
      return "";
    })
    .filter(Boolean)
    .join("\n");
}

/** Returns null for items that should not produce a bubble. */
export function renderThreadItem(item: unknown, key: string, monitor = false, startedAtMs?: number): ChatMsg | null {
  if (!item || typeof item !== "object") return null;
  const o = item as Record<string, unknown>;
  const type = typeof o.type === "string" ? o.type : "";
  const rendered = renderThreadItemBody(o, type, key, monitor, startedAtMs);
  if (!rendered) return null;
  // 统一注入协议主键：同一个 item 在历史与实时流里必须落到同一条气泡，
  // ChatView 的「历史 + 缓冲」合并按 itemId 去重（见 02-web-map 关键行为）。
  const itemId = rendered.itemId ?? asNonEmptyString(o.id);
  const withId = itemId ? { ...rendered, itemId } : rendered;
  // 气泡时间统一由本轮 turn 起点透出（历史 `Turn.startedAt` / 实时 `turn/started`）；
  // 若渲染体已自带 atMs（个别本地构造项）则不覆盖，缺失时间也不编造。
  if (startedAtMs == null || withId.atMs != null) return withId;
  return { ...withId, atMs: startedAtMs };
}

const CRON_CLIENT_ID = /^cron:(scheduled|test|manual):(monitor|regular):[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}:(\d{13})$/;
const MONITOR_PROMPT_HEADER = "\n\n【定时监控的调度配置】";
const MONITOR_SCHEDULE_LINE = /^[^\r\n]+。提示词中的监控频率如与此配置冲突，以调度配置为准。本轮已触发，请立即执行一次监控检查，后续触发由调度器负责。/;
const LEGACY_MONITOR_RULE = "+         如果按任务规则本轮应静默，最终回复仅填写 NO_REPLY。";
const TERMINAL_MONITOR_RESULT = /^<monitor-result status="(hit|miss|unknown)"\/>$/;

function parseCronUserItem(o: Record<string, unknown>, key: string, rawText: string, startedAtMs?: number): ChatMsg | null {
  const clientId = asNonEmptyString(o.clientId ?? o.client_id);
  const fields = clientId?.match(CRON_CLIENT_ID);
  const text = rawText.trimEnd().replace(/\r\n/g, "\n");
  const headerIndex = text.lastIndexOf(MONITOR_PROMPT_HEADER);
  const appended = headerIndex < 0 ? "" : text.slice(headerIndex + MONITOR_PROMPT_HEADER.length);
  const schedule = appended.match(MONITOR_SCHEDULE_LINE)?.[0];
  const question = schedule ? text.slice(0, headerIndex).trimEnd() : text;
  if (clientId && fields) {
    const trigger = fields[1] as CronConversationRun["trigger"];
    const kind = fields[2] as CronConversationRun["kind"];
    // 回放会重新分配 userMessage.id，用透传的 clientId 对齐实时项。
    return {
      key,
      itemId: clientId,
      role: "sys",
      text: "",
      cronRun: {
        trigger,
        kind,
        startedAtMs: Number(fields[3]),
        question: (kind === "monitor" ? question : text) || undefined,
      },
    };
  }
  if (!schedule || appended.slice(schedule.length) !== LEGACY_MONITOR_RULE) return null;
  return {
    key,
    role: "sys",
    text: "",
    cronRun: { trigger: "legacy", kind: "monitor", startedAtMs, question: question || undefined },
  };
}

function monitorAnswerText(text: unknown): string {
  return typeof text === "string" ? text.trim() : "";
}

function terminalMonitorStatus(text: string): ChatMsg["monitorResult"] {
  const lines = text.split(/\r?\n/);
  return lines[lines.length - 1].trim().match(TERMINAL_MONITOR_RESULT)?.[1] as ChatMsg["monitorResult"];
}

function parseMonitorAnswer(text: unknown, phase: unknown): { text: string; monitorResult?: ChatMsg["monitorResult"] } {
  const trimmed = monitorAnswerText(text);
  const status = terminalMonitorStatus(trimmed);
  const body = trimmed.replace(/<\/?monitor-result\b[^>\n]*(?:>|$)/gim, "")
    .split(/\r?\n/)
    .filter((line) => line.trim().toUpperCase() !== "NO_REPLY")
    .join("\n")
    .trim();
  if (phase === "commentary" || (phase === "partial_answer" && !status)) return { text: body };
  return {
    monitorResult: body ? status ?? "unknown" : "unknown",
    text: body || "本轮未保留核验详情。",
  };
}

function isUnfinishedMonitorAnswer(item: unknown): boolean {
  if (!item || typeof item !== "object") return false;
  const answer = item as Record<string, unknown>;
  return answer.type === "agentMessage" && answer.phase !== "commentary"
    && !terminalMonitorStatus(monitorAnswerText(answer.text));
}

export function renderHistoryTurn(turn: {
  id: string;
  startedAt?: number | null;
  status?: string;
  items?: unknown[];
}): ChatMsg[] {
  const startedAt = turn.startedAt;
  const startedAtMs = typeof startedAt === "number" && Number.isFinite(startedAt) && startedAt > 0
    ? (startedAt < 1e12 ? startedAt * 1000 : startedAt)
    : undefined;
  let monitor = false;
  const messages: ChatMsg[] = [];
  for (const [index, item] of (turn.items ?? []).entries()) {
    if (monitor && turn.status === "inProgress" && isUnfinishedMonitorAnswer(item)) continue;
    const message = renderThreadItem(item, `h:${turn.id}:${index}`, monitor, startedAtMs);
    if (!message) continue;
    if (message.cronRun || message.role === "user") monitor = message.cronRun?.kind === "monitor";
    messages.push({ ...message, turnId: turn.id });
  }
  return messages;
}

/** 纯渲染：只把 `ThreadItem` 映射成气泡字段，`key`/`itemId` 由外层统一附加。 */
function renderThreadItemBody(
  o: Record<string, unknown>,
  type: string,
  key: string,
  monitor: boolean,
  startedAtMs?: number,
): ChatMsg | null {
  switch (type) {
    case "agentMessage": {
      const answer = monitor ? parseMonitorAnswer(o.text, o.phase) : null;
      if (answer && !answer.text) return null;
      const text = answer?.text ?? (fullText(o.text) || "(空回复)");
      const images = extractMarkdownImages(text);
      const files = extractMarkdownFileLinks(text);
      return {
        key,
        role: "agent",
        text,
        monitorResult: answer?.monitorResult,
        images: images.length > 0 ? images : undefined,
        files: files.length > 0 ? files : undefined,
      };
    }
    case "userMessage": {
      const rawText = userContentText(o.content);
      const cron = parseCronUserItem(o, key, rawText, startedAtMs);
      if (cron) return cron;
      // 保留原始 `[skill ... meta="..."/]` 标签供气泡按元数据渲染块；复制/预览/TTS 各自 strip。
      const text = rawText || "(空消息)";
      const artifacts = extractUserContentArtifacts(o.content);
      const mdImages = extractMarkdownImages(text);
      const images = [...artifacts.images, ...mdImages].slice(0, 20);
      const files = artifacts.files.length > 0 ? artifacts.files : undefined;
      return {
        key,
        role: "user",
        text,
        images: images.length > 0 ? images : undefined,
        files,
      };
    }
    case "commandExecution": {
      const cmd = str(o.command, 500) || "(command)";
      const output = o.aggregatedOutput ?? o.aggregated_output;
      const exit = (o.exitCode ?? o.exit_code) as number | null | undefined;
      const status = typeof o.status === "string" ? (o.status as string) : null;
      const dur = typeof o.durationMs === "number" ? ` · ${o.durationMs}ms` : "";
      const tail = output ? str(output, 3000) : "(无输出)";
      const code = exit != null ? `\nexit ${String(exit)}` : "";
      return {
        key,
        role: "tool",
        kind: "commandExecution",
        title: cmd === "(command)" ? "命令执行" : `命令执行 · ${cmd}`,
        status,
        text: `${tail}${code}${dur}`,
      };
    }
    case "fileChange": {
      const changes = Array.isArray(o.changes) ? o.changes : [];
      const status = typeof o.status === "string" ? (o.status as string) : null;
      const files: SessionFile[] = [];
      const images: SessionImage[] = [];
      const paths: string[] = [];
      for (const c of changes) {
        const p = (c ?? {}) as Record<string, unknown>;
        const rawPath = str(p.path ?? p.new_path ?? p, 200);
        if (!rawPath) continue;
        const kind = fileChangeKindLabel(p.kind ?? p.changeKind ?? p.change_kind);
        files.push({ path: rawPath, kind, status });
        if (isImagePathLike(rawPath)) images.push({ src: rawPath });
        paths.push(rawPath);
        if (files.length >= 40) break;
      }
      return {
        key,
        role: "tool",
        kind: "fileChange",
        title: `文件编辑 ${changes.length} 个`,
        status,
        text: paths.slice(0, 20).join("\n") || "(无路径)",
        images: images.length > 0 ? images.slice(0, 20) : undefined,
        files: files.length > 0 ? files : undefined,
      };
    }
    case "mcpToolCall": {
      const status = typeof o.status === "string" ? (o.status as string) : null;
      const dur = typeof o.durationMs === "number" ? ` · ${o.durationMs}ms` : "";
      const errText = o.error ? `\nerror: ${str(o.error, 800)}` : "";
      const args = o.arguments ? `\nargs: ${str(o.arguments, 800)}` : "";
      const result = o.result ? `\nresult: ${str(o.result, 1500)}` : "";
      return {
        key,
        role: "tool",
        kind: "mcpToolCall",
        title: `MCP ${str(o.server, 60)}.${str(o.tool, 60)}`,
        status,
        text: `[${str(o.status, 40)}]${dur}${args}${result}${errText}`.trim() || "(无详情)",
      };
    }
    case "dynamicToolCall": {
      const status = typeof o.status === "string" ? (o.status as string) : null;
      const ns = typeof o.namespace === "string" && o.namespace ? `${o.namespace}.` : "";
      // JY 金融数据工具复用本形状：arguments 里带 query/endpoint，失败时 error 走 contentItems。
      // 中文标题走 `api/toolCardMap.ts`（13 个 JY 唯一真相源）；入参以 `query` 为准，
      // 兼容规范表别名 `input-query/input-q/q`。
      const args = (o.arguments ?? {}) as Record<string, unknown>;
      const jyQuery = getJyQueryText(args);
      const jyEndpoint = typeof args.endpoint === "string" ? (args.endpoint as string) : "";
      const contentItems = Array.isArray(o.contentItems) ? o.contentItems : [];
      const dynImages = extractDynamicImages(o.contentItems ?? o.content_items);
      const errorText = contentItems
        .map((c) => {
          const item = (c ?? {}) as Record<string, unknown>;
          return typeof item.text === "string" ? (item.text as string) : "";
        })
        .filter(Boolean)
        .join("\n");
      const dur = typeof o.durationMs === "number" ? ` · ${o.durationMs}ms` : "";
      const jyTitle = getJyCardTitle(o.tool);
      const isJy = isJyNamespace(o.namespace) && (jyTitle !== undefined || jyQuery !== "");
      const jyHead = isJy ? (jyTitle ?? str(o.tool, 60)) : "";
      // C区：扩展命名空间工具（memories/web/goal/image_gen），仅标题映射，展开不动。
      const extTitle = !isJy ? getExtCardTitle(o.namespace, o.tool) : undefined;
      return {
        key,
        role: "tool",
        kind: "dynamicToolCall",
        title: isJy
          ? jyQuery
            ? `${jyHead} · ${str(jyQuery, 120)}`
            : jyHead
          : extTitle
            ? extTitle
            : `${ns}${str(o.tool, 80)}`,
        status,
        text: isJy
          ? [`query: ${jyQuery}`, jyEndpoint ? `endpoint: ${jyEndpoint}` : "", errorText]
              .filter(Boolean)
              .join("\n") + dur
          : str(o.arguments, 1500) || "(无参数)",
        images: dynImages.length > 0 ? dynImages : undefined,
      };
    }
    case "functionCallOutput": {
      // B区：Core 函数工具输出（request_user_input/spawn_agent/update_plan 等）。
      // Wire: `ThreadItem::FunctionCallOutput { name, namespace, output }`，仅标题映射。
      // report_artifacts 为产物唯一真相源：output 为 {"artifacts":[{name,path,status}]}，解析为 files。
      const rawName = typeof o.name === "string" ? o.name : "";
      const ns =
        typeof o.namespace === "string" && o.namespace ? `${o.namespace}.` : "";
      const titleZh =
        getCoreCardTitle(rawName) ?? getExtCardTitle(o.namespace, rawName);
      const title = titleZh ?? (rawName ? `${ns}${str(rawName, 80)}` : "工具调用");
      const bodyText = getFunctionCallText(o.output);
      if (rawName.trim().toLowerCase() === "report_artifacts") {
        const files: SessionFile[] = [];
        const images: SessionImage[] = [];
        try {
          const parsed: unknown = JSON.parse(bodyText);
          const list: unknown[] = Array.isArray((parsed as Record<string, unknown>).artifacts)
            ? ((parsed as Record<string, unknown>).artifacts as unknown[])
            : [];
          for (const entry of list) {
            const rec = (entry ?? {}) as Record<string, unknown>;
            const rawPath = typeof rec.path === "string" ? rec.path.trim() : "";
            if (!rawPath) continue;
            const stRaw = typeof rec.status === "string" ? rec.status.trim().toLowerCase() : "";
            const status = stRaw === "created" || stRaw === "modified" ? stRaw : undefined;
            if (/\.(png|jpe?g|gif|webp|bmp|svg|ico|avif)$/i.test(rawPath)) {
              images.push({ src: rawPath });
            }
            files.push(status ? { path: rawPath, kind: "reported", status } : { path: rawPath, kind: "reported" });
            if (files.length >= 100) break;
          }
        } catch {
          // 解析失败则无产物，不抛错。
        }
        return {
          key,
          role: "tool",
          kind: "functionCallOutput",
          title,
          status: typeof o.status === "string" ? (o.status as string) : null,
          text: files.length > 0 ? files.map((f) => f.path).join("\n") : "(无产物)",
          images: images.length > 0 ? images.slice(0, 20) : undefined,
          files: files.length > 0 ? files : undefined,
        };
      }
      return {
        key,
        role: "tool",
        kind: "functionCallOutput",
        title,
        text: str(bodyText, 1500) || "(无详情)",
      };
    }
    case "collabAgentToolCall": {
      // B区：多智能体协作调用（spawn/send/wait/list 等）。
      // Wire: `ThreadItem::CollabAgentToolCall { tool, prompt, receiverThreadIds }`。
      const titleZh = getCollabCardTitle(o.tool) ?? "协作任务";
      const prompt = asShortText(o.prompt);
      // 钻取目标：receiverThreadIds[0]。spawn 时该 id 就是新派生的子线程
      // （core `multi_agents/spawn.rs` completed item 带 receiver_thread_ids），
      // 因此工具卡可直接跳到子代理运行过程；send/wait 类同理指向被操作的子线程。
      const receivers = Array.isArray(o.receiverThreadIds)
        ? o.receiverThreadIds
        : Array.isArray(o.receiver_thread_ids)
          ? o.receiver_thread_ids
          : [];
      const linkThreadId = receivers.find((v): v is string => typeof v === "string" && v.trim() !== "");
      return {
        key,
        role: "tool",
        kind: "collabAgentToolCall",
        title: prompt ? `${titleZh} · ${str(prompt, 120)}` : titleZh,
        status: typeof o.status === "string" ? (o.status as string) : null,
        text:
          [prompt ? `prompt: ${str(prompt, 500)}` : "", str(o.receiverThreadIds ?? o.receiver_thread_ids ?? "", 300)]
            .filter(Boolean)
            .join("\n") || str(o, 800),
        ...(linkThreadId ? { linkThreadId, linkTitle: titleZh } : {}),
      };
    }
    case "subAgentActivity": {
      // B区：子任务动态（started/interacted/interrupted/completed）。
      // Wire: `ThreadItem::SubAgentActivity { kind, agent_thread_id, agent_path, agent_title }`。
      // 展示名优先用户侧标题 agent_title；老记录没有时回退 canonical path 的最后一段
      // （如 /root/audit_demand → audit_demand），避免把完整路径当链接展示。
      const kindZh = getSubActivityTitle(o.kind) ?? "子任务动态";
      const rawPath = asShortText(o.agent_path ?? o.agentPath);
      const path = rawPath || asShortText(o.agent_thread_id ?? o.agentThreadId);
      const agentThreadId = asShortText(o.agent_thread_id ?? o.agentThreadId);
      const agentTitle = asShortText(o.agent_title ?? o.agentTitle);
      const fallbackName = rawPath
        ? rawPath.split("/").filter(Boolean).pop() ?? rawPath
        : path;
      const displayName = agentTitle ?? fallbackName;
      // 子 → 主的联系（agentPath=/root）：接收方就是主会话本身，钻取会把主线程
      // 当子层级 push 进覆盖层栈、面包屑嵌套一层主会话，故不落 linkThreadId，
      // 卡片只展示不可点。collabAgentToolCall 的同类卡在 items 层判不出根，
      // 由 ChatView 的 rootThreadId 守卫 + openChildThread 兜底拦截。
      const isRootAgent = rawPath === "/root";
      return {
        key,
        role: "tool",
        kind: "subAgentActivity",
        title: displayName ? `${kindZh} · ${str(displayName, 120)}` : kindZh,
        text: path || str(o, 800),
        ...(agentThreadId && !isRootAgent
          ? { linkThreadId: agentThreadId, linkTitle: displayName ?? kindZh }
          : {}),
      };
    }
    case "webSearch": {
      const q = str((o as Record<string, unknown>).query ?? (o as Record<string, unknown>).text ?? "", 200);
      return {
        key,
        role: "tool",
        kind: "webSearch",
        title: q ? `搜索 ${q}` : "网络搜索",
        text: str(o, 1200),
      };
    }
    case "reasoning": {
      const summary = Array.isArray(o.summary) ? o.summary : [];
      const content = Array.isArray(o.content) ? o.content : [];
      // summary 在前、content 在后；content 可能很长，渲染层负责折叠。
      const text = [...summary, ...content].map((p) => str(p, 4000)).filter(Boolean).join("\n");
      return text ? { key, role: "thinking", kind: "reasoning", title: "思考过程", text: str(text, 4000) } : null;
    }
    case "imageView": {
      const rawPath = str(o.path ?? o.filePath ?? o.file_path ?? "", 500);
      if (!rawPath) {
        return { key, role: "tool", kind: "imageView", title: "查看图片", text: "(无路径)" };
      }
      return {
        key,
        role: "agent",
        kind: "imageView",
        title: "查看图片",
        text: rawPath,
        images: [{ src: rawPath }],
        files: [{ path: rawPath, kind: "view" }],
      };
    }
    case "imageGeneration": {
      const saved = asNonEmptyString(o.savedPath ?? o.saved_path);
      const result = asNonEmptyString(o.result);
      const revised = asNonEmptyString(o.revisedPrompt ?? o.revised_prompt);
      const status = typeof o.status === "string" ? (o.status as string) : null;
      const images: SessionImage[] = [];
      const files: SessionFile[] = [];
      if (saved) {
        images.push({ src: saved, alt: revised ?? undefined });
        files.push({ path: saved, kind: "generated", status });
      } else if (result && result.length < 2000) {
        // `result` 为 base64 时不进直链（体积大且通知侧会被清空），只收短路径/URL。
        const looksPath =
          result.startsWith("http://") ||
          result.startsWith("https://") ||
          result.startsWith("/") ||
          /^[a-zA-Z]:[\\/]/.test(result);
        if (looksPath) {
          images.push({ src: result, alt: revised ?? undefined });
          files.push({ path: result, kind: "generated", status });
        }
      }
      const text = revised || saved || "(图片已生成)";
      return {
        key,
        role: "agent",
        kind: "imageGeneration",
        title: "生成图片",
        status,
        text: str(text, 500),
        images: images.length > 0 ? images : undefined,
        files: files.length > 0 ? files : undefined,
      };
    }
    case "plan":
      return { key, role: "agent", text: fullText(o.text) };
    case "hookPrompt":
      return null;
    default: {
      const detail = str(o, 800);
      const fallback = getThreadTypeTitle(type) ?? type ?? "工具调用";
      return { key, role: "tool", kind: type || "item", title: fallback || "工具调用", text: detail };
    }
  }
}

/** Delta notifications carry {thread_id, turn_id, item_id, delta}. */
export function isDeltaMethod(method: string): boolean {
  return method === "item/agentMessage/delta" || method.endsWith("/delta") || method.endsWith("Delta");
}

export function deltaRole(method: string): ChatMsg["role"] {
  if (method === "item/agentMessage/delta") return "agent";
  if (method.toLowerCase().includes("reasoning")) return "thinking";
  return "tool";
}

/** Best-effort title for a streaming bubble before item/completed arrives. */
export function deltaTitle(method: string): string | undefined {
  const m = method.toLowerCase();
  if (m.includes("reasoning")) return "思考过程";
  if (m.includes("commandexecution") || m.includes("commandexec")) return "命令执行中";
  if (m.includes("filechange")) return "文件编辑中";
  if (m.includes("mcp")) return "MCP 调用中";
  if (m.includes("plan")) return "计划生成中";
  if (m.includes("websearch")) return "搜索中";
  if (m.includes("collab") || m.includes("spawn_agent") || m.includes("subagent")) return "委派子任务中";
  if (m.includes("functioncall")) return "工具调用中";
  return undefined;
}
