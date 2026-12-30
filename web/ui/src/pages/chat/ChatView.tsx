import { useEffect, useMemo, useRef, useState } from "react";
import { getWsClient } from "../../api/ws-client";
import { XIAOQ_WS_URL, conversationReadState, field, numField, strField } from "../../api/types";
import { fetchModels, readConversationReadState, readThreadHistory, resumeThread, permissionPresetById, presetToSettingsUpdate, legacyToPresetId, setThreadSettings, splitModelRef, requestThreadTitle } from "../../api/xiaoq";
import type { ModelItem } from "../../api/types";
import { deltaRole, deltaTitle, isDeltaMethod, renderHistoryTurn, renderThreadItem } from "../../api/items";
import type { ChatMsg } from "../../api/items";
import { leave, show, syncFiles } from "../../features/artifacts/workspace";
import { Composer } from "../../features/composer/Composer";
import { MessageBubble } from "../../features/conversation/MessageBubble";
import { MsgBubble } from "../../features/conversation/MessageStream";
import { isInsufficientBalanceText } from "../../shared/lib/balanceError";
import { notifySessionExpired, notifyUnauthorized } from "../../shared/lib/io";
import { ThreadOverlay } from "../../features/conversation/ThreadOverlay";
import type { OverlayEntry } from "../../features/conversation/ThreadOverlay";
import "../../features/conversation/thread-overlay.css";
import { QueryIndex } from "../../features/conversation/QueryIndex";
import { useQueryIndexSync } from "../../features/conversation/useQueryIndexSync";
import { collectSessionArtifacts, SessionFilesPanel } from "../../features/conversation/SessionFilesPanel";
import "../../features/conversation/session-files.css";
import { ShareBar, ShareResultModal } from "../../features/conversation/ShareBar";
import "../../features/conversation/share-bar.css";
import { msgsToShareInput } from "../../features/conversation/useShareRounds";
import { fetchShareCapability, generateSharePng } from "../../entities/share/api";
import { currentWorkspace, useWebStore } from "../../app/store";
import { buildChannelPlatformMap, channelDisplayName, listChannelBindings } from "../../api/channels";
import { PERMISSION_PRESETS } from "../../api/xiaoq";
import { DropdownSelect } from "../../shared/ui-kit/DropdownSelect";
import { useConversationReadReceipt } from "./useConversationReadReceipt";
import "./chat-page.css";
import "../../features/conversation/message-bubble.css";

/** 底部提示四态（按 threadId 隔离，双任务并发不串）。 */
type TurnPhase = "准备中" | "思考中" | "调用工具中" | "回复中";

/** 上下文总窗口产品口径：统一按 1M tokens 展示。 */
const DEFAULT_CONTEXT_WINDOW = 1000000;

function groupChatRounds(messages: ChatMsg[], collapseMonitorMisses: boolean) {
  const groups: ChatMsg[][] = [];
  let current: ChatMsg[] = [];
  for (const message of messages) {
    if ((message.role === "user" || message.cronRun) && current.length > 0) {
      groups.push(current);
      current = [];
    }
    current.push(message);
  }
  if (current.length > 0) groups.push(current);

  let latestMissIndex = -1;
  const rounds = groups.map((msgs, index) => {
    const run = msgs[0].cronRun;
    let lastAgent: ChatMsg | undefined;
    let monitorResult: ChatMsg["monitorResult"];
    for (const message of msgs) {
      if (message.role === "agent") lastAgent = message;
      if (run?.kind === "monitor" && message.monitorResult) monitorResult = message.monitorResult;
    }
    if (monitorResult === "miss") latestMissIndex = index;
    return {
      msgs,
      run,
      lastAgent,
      monitorResult,
      turnIds: [...new Set(msgs.map((message) => message.turnId).filter((id): id is string => !!id))],
    };
  });

  if (!collapseMonitorMisses || latestMissIndex < 0) return rounds;
  // 只折叠自动轮次的未命中展示。完整消息继续保存在对话历史中。
  return rounds.filter((round, index) => round.monitorResult !== "miss" || index === latestMissIndex);
}

/** 无工作区 / 无会话时的占位（沿用 home/task 背景与居中布局）。 */
function ChatPlaceholder({ text }: { text: string }) {
  return (
    <div className="home-task chat-page">
      <div className="home-task__bg" aria-hidden="true">
        <div className="home-task__bg-image" />
        <div className="home-task__bg-decor" />
      </div>
      <div className="chat-page__placeholder">
        <img
          className="chat-page__placeholder-avatar"
          src="/figma/home-robot-5be94d.png"
          alt=""
          aria-hidden="true"
        />
        <p className="chat-page__placeholder-text">{text}</p>
      </div>
    </div>
  );
}

function reportTurnUnauthorized(threadId: string, error: unknown): void {
  const info = field(error, "codexErrorInfo", "codex_error_info");
  const hasUnauthorizedStatus = info && typeof info === "object" &&
    Object.values(info).some((detail) => numField(detail, "httpStatusCode", "http_status_code") === 401);
  if (info !== "unauthorized" && !hasUnauthorizedStatus) return;

  // 自定义模型的 API key 与聚源登录会话独立。
  const provider = useWebStore.getState().threads.find((thread) => thread.id === threadId)?.model_provider;
  if (!provider || provider === "gildata") notifyUnauthorized();
}

/** Human-readable turn error. TurnError.message is often JSON-encoded. */
function describeTurnError(err: unknown): string {
  if (!err || typeof err !== "object") return "未知错误";
  const o = err as Record<string, unknown>;
  const raw = typeof o.message === "string" ? o.message : JSON.stringify(err);
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const inner = parsed.error as Record<string, unknown> | undefined;
    const msg =
      (inner && typeof inner.message === "string" && inner.message) ||
      (typeof parsed.message === "string" && parsed.message) ||
      raw;
    const type = (inner && typeof inner.type === "string" && inner.type) || "";
    // Surface actionable hint for the known proxy/model mismatch.
    const hint =
      msg.includes("ModelProtocolUnsupported") || msg.includes("does not support this protocol")
        ? "（该模型不支持当前协议，请在顶部切换其他模型后重试）"
        : "";
    return `${type ? `[${type}] ` : ""}${msg.slice(0, 400)}${hint}`;
  } catch {
    return raw.slice(0, 400);
  }
}

/**
 * 是否为会话失效（登录态过期）：app-server 把 401 / 上游业务码 `20002` 收敛成
 * `codexErrorInfo = "unauthorized"`（`CodexErr::RefreshTokenFailed` 或 401 的
 * `UnexpectedStatus` 都映射到这里）。命中即交给全局登出流程，不再追加错误气泡。
 *
 * 兜底只看明确短语（token失效/无效的token 等），不裸匹配 `token`，避免误踢已登录用户。
 */
function isSessionExpiredTurnError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const o = err as Record<string, unknown>;
  const info = o.codexErrorInfo ?? o.codex_error_info;
  const kind =
    typeof info === "string"
      ? info
      : info && typeof info === "object"
        ? Object.keys(info as Record<string, unknown>)[0] ?? ""
        : "";
  if (kind === "unauthorized") return true;
  return /token\s*失效|无效的\s*token|invalid\s*token|token\s*expired|登录.*(失效|过期)|重新登录/i.test(
    describeTurnError(err),
  );
}

function mergeMessageText(history: ChatMsg, live: ChatMsg) {
  const monitorResult = history.monitorResult ?? live.monitorResult;
  // 监控终态的可读正文优先，较长的旧文本可能包含内部状态行。
  const preferHistory = history.monitorResult || (!live.monitorResult && history.text.length >= live.text.length);
  return {
    text: preferHistory ? history.text : live.text,
    monitorResult,
    streaming: !monitorResult && (live.streaming === true || history.streaming === true),
  };
}

export function ChatView() {
  const {
    workspaces, currentWorkspaceId, activeThreadId, threads,
    preferredModel, setPreferredModel, updateThreadModel, updateThreadName,
    preferredSandbox, setPreferredSandbox,
    preferredApprovalPolicy, setPreferredApprovalPolicy,
    preferredPreset, setPreferredPreset,
  } = useWebStore();
  const ws = currentWorkspace(workspaces, currentWorkspaceId);
  const activeThread = threads.find((t) => t.id === activeThreadId) ?? null;
  /** 渠道平台：threadId -> platform（老数据缺失为 null，兜底 `小Q`；失败留空不挡标题）。 */
  const [channelPlatformMap, setChannelPlatformMap] = useState<Record<string, string | null>>({});
  useEffect(() => {
    let cancelled = false;
    void listChannelBindings()
      .then((bindings) => {
        if (cancelled) return;
        const next = buildChannelPlatformMap(bindings);
        setChannelPlatformMap((prev) => {
          const a = Object.keys(prev);
          const b = Object.keys(next);
          if (a.length === b.length && b.every((k) => prev[k] === next[k])) return prev;
          return next;
        });
      })
      .catch(() => {
        // 渠道绑定拉取失败不挡正常标题。
      });
    return () => {
      cancelled = true;
    };
    // 切换对话时若命中未知 id 则补拉一次（绑定表极小，失败静默）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeThreadId]);
  const [msgs, setMsgs] = useState<ChatMsg[]>([]);
  const [models, setModels] = useState<ModelItem[]>([]);
  const [switching, setSwitching] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  /** 对话分享截图：分享模式 + 轮次勾选 + 生成态 + 结果图（后端 Edge 后台渲染，不支持的系统直接 toast）。 */
  const [shareMode, setShareMode] = useState(false);
  const [shareSelected, setShareSelected] = useState<ReadonlySet<number>>(() => new Set());
  const [shareGenerating, setShareGenerating] = useState(false);
  const [shareImageUrl, setShareImageUrl] = useState<string | null>(null);
  const [shareImageBlob, setShareImageBlob] = useState<Blob | null>(null);
  const [shareFileName, setShareFileName] = useState("");
  const shareObjectUrlRef = useRef<string | null>(null);
  /** 本地在途发送（turn/start 已发、turn/started 未到）：按 threadId 隔离，支持双任务并发。 */
  const [sendingThreads, setSendingThreads] = useState<ReadonlySet<string>>(() => new Set());
  /** 服务端运行中（busyRef 的渲染镜像）：按 threadId 隔离，切线程不串。 */
  const [runningThreads, setRunningThreads] = useState<ReadonlySet<string>>(() => new Set());
  /** 上下文占用：used 取 thread/tokenUsage/updated 的 active（实际窗口占用）；window 优先后端 model_context_window，无则回落 1M。total 仅悬停展示累计。 */
  const [usageByThread, setUsageByThread] = useState<Record<string, { used: number; window: number; total: number }>>({});
  /** 底部提示四态：准备中（刚发送/turn/started）→ 思考中（reasoning delta）/调用工具中（工具 delta）/回复中（agentMessage delta）。按 threadId 隔离。 */
  const [turnPhaseByThread, setTurnPhaseByThread] = useState<Record<string, TurnPhase>>({});
  const msgsRef = useRef<HTMLDivElement | null>(null);
  const hydratingRepliesRef = useRef(new Map<string, Array<{ item: Record<string, unknown>; turnId: string | null }>>());
  /** 粘底标记：用户滚到距底 120px 内视为跟随；主动上翻历史则暂停抢滚，回到底部自动恢复。 */
  const stickRef = useRef(true);
  /** 右侧对话定位：主会话独立实例（覆盖层另有一实例，打开时盖住本层，钻取态显示子会话目录）。 */
  const { queries: queryQueries, activeKey: queryActiveKey, handleScroll: handleQueryScroll, scrollToQuery } =
    useQueryIndexSync(msgs, msgsRef, activeThreadId);
  const activeRef = useRef<string | null>(activeThreadId);
  const buffersRef = useRef(new Map<string, ChatMsg[]>());
  const streamKeysRef = useRef(new Map<string, Map<string, string>>());
  const turnRefByThread = useRef(new Map<string, string | null>());
  const busyRef = useRef(new Set<string>());
  const watchdogRef = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const lastUserTextRef = useRef(new Map<string, string>());
  /** 已请求过 AI 标题的线程（本页生命周期内只请求一次，服务端还有一次性闸门兜底）。 */
  const titleRequestedRef = useRef(new Set<string>());
  // Product cards come only from the report_artifacts tool call.
  const turnStartAtRef = useRef(new Map<string, number>());
  /** 当前线程是否本地在途（按 threadId 隔离，A 发完切 B 再发不覆盖）。 */
  const sendingHere = activeThreadId ? sendingThreads.has(activeThreadId) : false;
  /** 当前线程是否服务端运行中（runningThreads 为 busyRef 的渲染镜像）。 */
  const hasRunningTurn = activeThreadId ? runningThreads.has(activeThreadId) : false;
  /** 当前线程的底部提示（缺省准备中；后台线程的 phase 只存 map，不污染当前视图）。 */
  const turnPhase: TurnPhase = (activeThreadId ? turnPhaseByThread[activeThreadId] : undefined) ?? "准备中";
  const turnRunning = sendingHere || hasRunningTurn;

  /**
   * 子代理钻取栈（页内覆盖层）：`[]` = 未打开；栈顶为当前展示层。
   * 与主会话同一份 buffer 源——子线程的 item 事件本来就按 threadId 落进 `buffersRef`，
   * 这里只把「栈顶那份」镜像成 React state 触发重渲染（见 `writeBuffer`）。
   */
  const [overlay, setOverlay] = useState<OverlayEntry[]>([]);
  const readReceipt = useConversationReadReceipt(activeThreadId, overlay.length === 0, msgs);
  /** 供通知回调（闭包陈旧）读到最新栈顶。 */
  const overlayRef = useRef<OverlayEntry[]>([]);
  overlayRef.current = overlay;

  activeRef.current = activeThreadId;

  function readBuffer(threadId: string): ChatMsg[] {
    return buffersRef.current.get(threadId) ?? [];
  }

  function writeBuffer(threadId: string, next: ChatMsg[]) {
    buffersRef.current.set(threadId, next);
    if (activeRef.current === threadId) setMsgs([...next]);
    // 子线程实时跟流：仅当覆盖层正显示这一层时把内容镜像进 state（非栈顶层只更新 ref 缓存）。
    const stack = overlayRef.current;
    if (stack.length > 0 && stack[stack.length - 1].threadId === threadId) {
      setOverlay((prev) =>
        prev.length > 0 && prev[prev.length - 1].threadId === threadId
          ? prev.map((e, i) => (i === prev.length - 1 ? { ...e, msgs: next } : e))
          : prev,
      );
    }
  }

  function pushToThread(threadId: string, m: ChatMsg) {
    writeBuffer(threadId, [...readBuffer(threadId), m]);
  }

  /** 剥掉终态错误气泡的通道前缀（`出错：/turn 失败:`），仅留正文作同轮去重比对。 */
  function errorBodyOf(text: string): string {
    return text.replace(/^(turn\s*失败\s*[:：]\s*|出错\s*[:：]\s*)/, "").trim();
  }

  /**
   * 聚粒不足终态提示：同一轮服务端会连发两条（`error`(willRetry=false) 与
   * `turn/completed`(failed)），文案都带欠费原文。统一成一条卡片，正文去掉
   * “出错：/turn 失败:” 前缀（`InsufficientBalanceNotice` 直接展示该文案）。
   */
  function pushInsufficientBalanceNotice(threadId: string, rawText: string) {
    const text = errorBodyOf(rawText);
    const buf = readBuffer(threadId);
    let hit = -1;
    for (let i = buf.length - 1; i >= 0; i -= 1) {
      const m = buf[i];
      if (m.role === "sys" && isInsufficientBalanceText(m.text)) {
        hit = i;
        break;
      }
    }
    if (hit >= 0) {
      // 已有卡片：更新文案（后到的更完整），不新增重复提示。
      writeBuffer(threadId, buf.map((m, i) => (i === hit ? { ...m, text: text || m.text } : m)));
      return;
    }
    pushToThread(threadId, { key: `b:${Date.now()}`, role: "sys", text });
  }

  /**
   * 普通终态错误气泡（同轮只留第一条）：服务端同轮会连发 `error` 与
   * `turn/completed`(failed)/`turn/failed`，正文相同只是前缀不同
   * （`出错：…` vs `turn 失败: …`），此前两条都显示。剥前缀比正文，
   * 往回扫到上一条用户消息为止——同轮重复不再追加，下一轮重新发送后照常提示。
   */
  function pushSysErrorOnce(threadId: string, m: ChatMsg) {
    const body = errorBodyOf(m.text);
    if (body) {
      const buf = readBuffer(threadId);
      for (let i = buf.length - 1; i >= 0; i -= 1) {
        const prev = buf[i];
        if (prev.role === "user") break;
        if (prev.role === "sys" && errorBodyOf(prev.text) === body) return;
      }
    }
    pushToThread(threadId, m);
  }

  /** 同一 itemId 在「历史」与「实时流」里必须复用同一个气泡键。
   * 历史先登记 `h:...`，后续 delta/completed 就落在历史那条气泡上，
   * 不再各建一条（重复消息的根因之一）。 */
  function ensureItemKey(threadId: string, itemId: string, fallback: string): string {
    let perThread = streamKeysRef.current.get(threadId);
    if (!perThread) {
      perThread = new Map();
      streamKeysRef.current.set(threadId, perThread);
    }
    const existing = perThread.get(itemId);
    if (existing) return existing;
    perThread.set(itemId, fallback);
    return fallback;
  }

  function upsertStream(
    threadId: string,
    itemId: string,
    role: ChatMsg["role"],
    delta: string,
    title?: string,
    turnId?: string | null,
  ) {
    const key = ensureItemKey(threadId, itemId, `s:${threadId}:${itemId}`);
    const buf = readBuffer(threadId);
    const found = buf.find((m) => m.key === key);
    const next = found
      ? buf.map((m) =>
          m.key === key
            ? { ...m, text: m.text + delta, streaming: true, turnId: turnId ?? m.turnId }
            : m,
        )
      : [
          ...buf,
          {
            key,
            itemId,
            role,
            text: delta,
            streaming: true,
            title,
            turnId: turnId ?? undefined,
            atMs: turnId ? turnStartAtRef.current.get(`${threadId}:${turnId}`) : undefined,
          },
        ];
    writeBuffer(threadId, next);
  }

  function inputForTurn(threadId: string, turnId?: string | null): ChatMsg | undefined {
    if (!turnId) return undefined;
    const messages = readBuffer(threadId);
    const pendingUserText = lastUserTextRef.current.get(threadId);
    for (let index = messages.length - 1; index >= 0; index--) {
      const message = messages[index];
      // 乐观发送的真实问句尚无 turnId，先以其为界，避免影响用户中途追问。
      if (message.role === "user" && (
        message.turnId === turnId || (!message.turnId && pendingUserText === message.text)
      )) return message;
      if (message.turnId === turnId && message.cronRun) return message;
    }
    return undefined;
  }

  function finalizeItem(threadId: string, item: Record<string, unknown>, turnId?: string | null) {
    // 实时气泡时间：优先本轮 `turn/started` 起点，缺失（极少数乱序）用本地时钟兜底，保证 footer 有时间。
    const startedAtMs =
      (turnId ? turnStartAtRef.current.get(`${threadId}:${turnId}`) : undefined) ?? Date.now();
    const monitor = inputForTurn(threadId, turnId)?.cronRun?.kind === "monitor";
    const rendered = renderThreadItem(item, `c:${threadId}:${Date.now()}`, monitor, startedAtMs);
    if (!rendered) return;
    // Skip the server echo of our own just-sent message.
    if (rendered.role === "user") {
      const last = lastUserTextRef.current.get(threadId);
      if (last && rendered.text === last) {
        lastUserTextRef.current.delete(threadId);
        if (turnId) {
          // 乐观气泡收到真实 turnId 后纳入同一轮的来源判定和产物归属。
          const buf = readBuffer(threadId);
          for (let index = buf.length - 1; index >= 0; index--) {
            const message = buf[index];
            if (message.role === "user" && !message.turnId && message.text === last) {
              writeBuffer(threadId, buf.map((m, at) => at === index ? { ...m, turnId } : m));
              break;
            }
          }
        }
        return;
      }
    }
    const { itemId } = rendered;
    const key = itemId
      ? ensureItemKey(threadId, itemId, `c:${threadId}:${itemId}`)
      : rendered.key;
    const withTurn: ChatMsg = { ...rendered, key, turnId: turnId ?? undefined };
    const buf = readBuffer(threadId);
    const next = buf.some((m) => m.key === key)
      ? buf.map((m) => (m.key === key ? { ...withTurn, streaming: false } : m))
      : [...buf, withTurn];
    writeBuffer(threadId, next);
  }

  function dismissTimeoutNotice(threadId: string) {
    const key = `timeout:${threadId}`;
    const buf = readBuffer(threadId);
    if (!buf.some((m) => m.key === key)) return;
    writeBuffer(threadId, buf.filter((m) => m.key !== key));
  }

  function dismissRunningNotice(threadId: string) {
    const key = `r:${threadId}`;
    const buf = readBuffer(threadId);
    if (!buf.some((m) => m.key === key)) return;
    writeBuffer(threadId, buf.filter((m) => m.key !== key));
  }

  function dismissRetryNotice(threadId: string) {
    const stable = `retry:${threadId}`;
    const buf = readBuffer(threadId);
    if (!buf.some((m) => m.key === stable || (m.key.startsWith("e:") && m.text.startsWith("模型请求出错，正在重试")))) return;
    writeBuffer(
      threadId,
      buf.filter((m) => !(m.key === stable || (m.key.startsWith("e:") && m.text.startsWith("模型请求出错，正在重试")))),
    );
  }

  function dismissTransientNotices(threadId: string) {
    dismissTimeoutNotice(threadId);
    dismissRunningNotice(threadId);
    dismissRetryNotice(threadId);
  }

  function upsertRetryNotice(threadId: string, text: string) {
    const key = `retry:${threadId}`;
    const buf = readBuffer(threadId);
    // 先收敛历史堆叠的 e: 重试气泡，再稳定更新同一条，避免每次重试追加一条。
    const withoutLegacy = buf.filter((m) => !(m.key.startsWith("e:") && m.text.startsWith("模型请求出错，正在重试")));
    const at = withoutLegacy.findIndex((m) => m.key === key);
    if (at >= 0) {
      const cur = withoutLegacy[at];
      if (cur.text === text) {
        if (withoutLegacy.length !== buf.length) writeBuffer(threadId, withoutLegacy);
        return;
      }
      const next = [...withoutLegacy];
      next[at] = { ...cur, text };
      writeBuffer(threadId, next);
    } else {
      writeBuffer(threadId, [...withoutLegacy, { key, role: "sys", text }]);
    }
  }

  function clearWatchdog(threadId: string) {
    const wd = watchdogRef.current.get(threadId);
    if (wd) {
      clearTimeout(wd);
      watchdogRef.current.delete(threadId);
    }
  }

  function armWatchdog(threadId: string) {
    clearWatchdog(threadId);
  }

  function markSending(threadId: string) {
    setSendingThreads((prev) => {
      if (prev.has(threadId)) return prev;
      const next = new Set(prev);
      next.add(threadId);
      return next;
    });
  }

  function unmarkSending(threadId: string) {
    setSendingThreads((prev) => {
      if (!prev.has(threadId)) return prev;
      const next = new Set(prev);
      next.delete(threadId);
      return next;
    });
  }

  function markRunning(threadId: string) {
    busyRef.current.add(threadId);
    setRunningThreads((prev) => {
      if (prev.has(threadId)) return prev;
      const next = new Set(prev);
      next.add(threadId);
      return next;
    });
  }

  function unmarkRunning(threadId: string) {
    busyRef.current.delete(threadId);
    setRunningThreads((prev) => {
      if (!prev.has(threadId)) return prev;
      const next = new Set(prev);
      next.delete(threadId);
      return next;
    });
  }

  function setThreadPhase(threadId: string, phase: TurnPhase) {
    setTurnPhaseByThread((prev) => (prev[threadId] === phase ? prev : { ...prev, [threadId]: phase }));
  }

  function clearThreadFlight(threadId: string) {
    unmarkRunning(threadId);
    unmarkSending(threadId);
    turnRefByThread.current.set(threadId, null);
    clearWatchdog(threadId);
    dismissTransientNotices(threadId);
  }

  /**
   * 首轮结束且线程还没有自定义名时，让服务端用当前模型生成标题（一次）。
   *
   * 是否够长、是否已有名字都由服务端判定（它读 `thread/read`），这里只做「每线程只发一次」，
   * 避免每轮 turn 完成都打一次接口。失败无感知，标题回落首问原文。
   */
  function maybeRequestThreadTitle(threadId: string, turnId?: string | null) {
    if (titleRequestedRef.current.has(threadId)) return;
    const t = useWebStore.getState().threads.find((x) => x.id === threadId);
    if (!t || t.name) return;
    titleRequestedRef.current.add(threadId);
    // turnId 透传给服务端做 gildata 追踪头对齐（x-question-id/X-Root-Question-Id）。
    void requestThreadTitle(threadId, undefined, turnId ?? undefined);
  }

  /**
   * 是否为「主会话列表里的线程」。
   *
   * 子代理线程（`source=subAgent`）不在 `thread/list` 默认结果里（`INTERACTIVE_SESSION_SOURCES` 过滤，
   * 见 codex-rs/rollout），所以它必然不在 store.threads。凡是列表之外的 threadId（子代理、
   * 已删除线程）都不应触发生成标题/扫工作区产物这类「主会话专属」副作用。
   */
  function isListedThread(threadId: string): boolean {
    return useWebStore.getState().threads.some((x) => x.id === threadId);
  }

  /** 拉一层子线程历史并回填（覆盖层首次打开 / 重试用）。失败保留栈但标记错误。 */
  async function loadOverlayHistory(threadId: string) {
    setOverlay((prev) =>
      prev.map((e) => (e.threadId === threadId ? { ...e, status: "loading", error: undefined } : e)),
    );
    const { turns, live } = await readThreadHistory(threadId);
    const loaded = turns.flatMap(renderHistoryTurn);
    // 历史 ⋈ 已到达的实时流：同一 itemId 落同一条（历史正文优先补齐更完整的一份），
    // 与主会话 `activeThreadId` 合并口径一致，只是不做乐观气泡抵消（子线程没有本地回显）。
    const liveBuf = readBuffer(threadId);
    const keyByItem = new Map<string, string>();
    for (const m of loaded) if (m.itemId) keyByItem.set(m.itemId, m.key);
    const merged = loaded.map((m) => ({ ...m }));
    const indexByKey = new Map<string, number>();
    merged.forEach((m, i) => indexByKey.set(m.key, i));
    const extra: ChatMsg[] = [];
    for (const m of liveBuf) {
      if (m.itemId) {
        const at = indexByKey.get(keyByItem.get(m.itemId) ?? "");
        if (at !== undefined) {
          const cur = merged[at];
          merged[at] = {
            ...cur,
            ...mergeMessageText(cur, m),
            ...(m.linkThreadId ? { linkThreadId: m.linkThreadId, linkTitle: m.linkTitle } : {}),
          };
          continue;
        }
      }
      extra.push(m);
    }
    const all = [...merged, ...extra];
    // 历史键登记进 streamKeys，后续 delta/completed 续写同一条气泡（与主会话同规则）。
    let perThread = streamKeysRef.current.get(threadId);
    if (!perThread) {
      perThread = new Map();
      streamKeysRef.current.set(threadId, perThread);
    }
    for (const [itemId, key] of keyByItem) perThread.set(itemId, key);
    // 读到的历史也要进 buffer：非栈顶层再切回来时可即时渲染，且不会丢实时增量。
    buffersRef.current.set(threadId, all);
    // live=false 且历史为空 = 拉取失败（未连接/超时/线程已被清理），给错误态 + 重试；
    // 有实时气泡时按成功处理（至少能看到已到达的内容，不拿错误条盖住）。
    const failed = !live && turns.length === 0 && all.length === 0;
    setOverlay((prev) =>
      prev.map((e) =>
        e.threadId === threadId
          ? failed
            ? { ...e, msgs: all, status: "error", error: "未连接 app-server 或读取超时" }
            : { ...e, msgs: all, status: "ok", error: undefined }
          : e,
      ),
    );
  }

  /**
   * 打开（或继续下钻到）一个子线程。
   * - 已在栈内：回跳到该层（防环，与源 `pushTaskDrilldown` 的 some() 守卫同语义）；
   * - 否则入栈：先按 buffer 立即渲染，再拉历史补齐，并 `thread/resume` 兜底 attach
   *   （子线程可能早于本连接创建，未 attach 收不到实时事件）。
   */
  function openChildThread(threadId: string, title: string) {
    if (!threadId) return;
    // 兜底：钻取目标是主会话本身（子→主的 send_message 卡）时禁止入栈，
    // 否则覆盖层面包屑会把主会话当子层级嵌套一层。按钮层已按 rootThreadId 隐藏，
    // 这里防任何其它入口绕进来。
    if (threadId === activeRef.current) return;
    const existing = overlayRef.current.findIndex((e) => e.threadId === threadId);
    if (existing >= 0) {
      setOverlay((prev) => prev.slice(0, existing + 1));
      return;
    }
    const entry: OverlayEntry = {
      threadId,
      title: title || threadId,
      msgs: readBuffer(threadId),
      status: "loading",
      running: busyRef.current.has(threadId),
    };
    setOverlay((prev) => [...prev, entry]);
    void loadOverlayHistory(threadId);
    void resumeThread(threadId);
  }

  /** 退出覆盖层（面包屑点「主会话」/ `Esc`）：回主会话原文，主会话消息与 buffer 均不动。 */
  function closeOverlay() {
    setOverlay([]);
  }

  // Single global subscription: routes every thread's events into its own
  // buffer so background turns are not lost when the user switches threads.
  useEffect(() => {
    const c = getWsClient(XIAOQ_WS_URL);
    const off = c.onNotification((n) => {
      const p = (n.params ?? {}) as Record<string, unknown>;
      const notifThreadId = strField(p, "threadId", "thread_id");
      if (!notifThreadId) return;
      const threadId = notifThreadId;
      const tid = strField(p, "turnId", "turn_id");
      const isActive = activeRef.current === threadId;

      if (n.method === "thread/readState/changed") {
        const receipt = conversationReadState(field(p, "readState", "read_state"));
        if (isActive && receipt) readReceipt.observeLiveReceipt(threadId, receipt, c.connectionGeneration);
        return;
      }

      if (n.method === "thread/tokenUsage/updated") {
        const tu = field<Record<string, unknown>>(p, "tokenUsage", "token_usage");
        if (tu) {
          const total = field<Record<string, unknown>>(tu, "total");
          const totalRaw = numField(total ?? {}, "totalTokens", "total_tokens");
          const totalNum =
            typeof totalRaw === "number" && Number.isFinite(totalRaw) ? Math.max(0, Math.floor(totalRaw)) : 0;
          // active 为实际窗口占用；老后端/旧 rollout 无该字段时回落累计（仍会被 clamp，不虚增）。
          const activeRaw = numField(tu, "activeContextTokens", "active_context_tokens");
          const activeNum =
            typeof activeRaw === "number" && Number.isFinite(activeRaw)
              ? Math.max(0, Math.floor(activeRaw))
              : null;
          // 窗口优先后端 model_context_window（gildata/默认已统一 1M），无则回落 1M。
          const winRaw = numField(tu, "modelContextWindow", "model_context_window");
          const win =
            typeof winRaw === "number" && Number.isFinite(winRaw) && winRaw > 0
              ? Math.floor(winRaw)
              : DEFAULT_CONTEXT_WINDOW;
          // used 取 active，缺失时用累计；封顶 window，避免累计超窗恒 100%。
          const used = Math.min(activeNum ?? totalNum, win);
          setUsageByThread((prev) => {
            const cur = prev[threadId];
            if (cur && cur.used === used && cur.window === win && cur.total === totalNum) return prev;
            return { ...prev, [threadId]: { used, window: win, total: totalNum } };
          });
        }
        return;
      }

      if (n.method === "turn/started") {
        const started = field<{ id?: unknown }>(p, "turn");
        const startedId = (typeof started?.id === "string" ? started.id : null) ?? tid;
        const state = useWebStore.getState();
        if (state.threadSendStatuses.get(threadId) === "running") {
          state.setThreadSendStatus(threadId, null);
        }
        if (startedId) turnRefByThread.current.set(threadId, startedId);
        if (startedId) {
          const nowMs = Date.now();
          turnStartAtRef.current.set(`${threadId}:${startedId}`, nowMs);
        }
        markRunning(threadId);
        setThreadPhase(threadId, "准备中");
        dismissTransientNotices(threadId);
        armWatchdog(threadId);
        // 子代理：覆盖层正看着这一层时同步「运行中」标记（连带看后仍能刷新）。
        setOverlay((prev) =>
          prev.some((e) => e.threadId === threadId)
            ? prev.map((e) => (e.threadId === threadId ? { ...e, running: true } : e))
            : prev,
        );
        if (isActive) {
          setErr(null);
        }
        return;
      }
      const currentTurn = turnRefByThread.current.get(threadId);
      if (tid && currentTurn && tid !== currentTurn) return;

      const delta = strField(p, "delta");
      const pItemId = strField(p, "itemId", "item_id");
      if (isDeltaMethod(n.method) && pItemId && typeof delta === "string") {
        const role = deltaRole(n.method);
        const deltaTurnId = tid ?? currentTurn ?? null;
        const input = role === "agent" ? inputForTurn(threadId, deltaTurnId) : undefined;
        // 监控结论含内部状态行。等完整的 agent item 再展示核验正文，工具进度照常流式更新。
        const waitForInput = !input && hydratingRepliesRef.current.has(threadId);
        if (role !== "agent" || (!waitForInput && input?.cronRun?.kind !== "monitor")) {
          upsertStream(threadId, pItemId, role, delta, deltaTitle(n.method), deltaTurnId);
        }
        dismissTransientNotices(threadId);
        armWatchdog(threadId);
        // 真实状态：reasoning→思考中，agentMessage→回复中，其余工具类 delta→调用工具中（按线程记，当前视图自动派生）。
        if (role === "thinking") setThreadPhase(threadId, "思考中");
        else if (role === "agent") setThreadPhase(threadId, "回复中");
        else setThreadPhase(threadId, "调用工具中");
        if (isActive) {
          setErr(null);
        }
        return;
      }
      const completedItem = field(p, "item");
      if (n.method === "item/completed" && completedItem && typeof completedItem === "object") {
        const item = completedItem as Record<string, unknown>;
        const itemTurnId = tid ?? currentTurn ?? null;
        const pending = hydratingRepliesRef.current.get(threadId);
        if (pending && item.type === "agentMessage" && !inputForTurn(threadId, itemTurnId)) {
          pending.push({ item, turnId: itemTurnId });
        } else {
          finalizeItem(threadId, item, itemTurnId);
        }
        dismissTransientNotices(threadId);
        armWatchdog(threadId);
        {
          const t = typeof item.type === "string" ? item.type : "";
          if (t === "reasoning") setThreadPhase(threadId, "思考中");
          else if (t === "agentMessage") setThreadPhase(threadId, "回复中");
          else if (t && t !== "userMessage") setThreadPhase(threadId, "调用工具中");
        }
        if (isActive) {
          setErr(null);
        }
        return;
      }
      if (n.method === "turn/completed") {
        const turn = field<Record<string, unknown>>(p, "turn");
        const status = strField(turn, "status");
        const turnError = field(turn, "error");
        const doneTurnId = strField(turn, "id") ?? tid ?? currentTurn ?? null;
        if (status === "failed") {
          reportTurnUnauthorized(threadId, turnError);
          dismissTransientNotices(threadId);
          if (isSessionExpiredTurnError(turnError)) {
            // 会话失效：交给全局登出流程跳登录，不追加错误气泡；
            // 但本分支的收敛动作（清 streaming / clearThreadFlight）仍要照常执行。
            notifySessionExpired();
          } else {
            const failedText = describeTurnError(turnError);
            if (isInsufficientBalanceText(failedText)) {
              pushInsufficientBalanceNotice(threadId, failedText);
            } else {
              pushSysErrorOnce(threadId, { key: `f:${Date.now()}`, role: "sys", text: `turn 失败: ${failedText}` });
            }
          }
          if (isActive) setErr(null);
        } else {
          // 成功恢复：清瞬态重试/进行中/超时与顶部横幅；用量只进 header，不再刷屏。
          dismissTransientNotices(threadId);
          if (isActive) setErr(null);
        }
        // 终态自愈：turn 结束后不允许任何气泡还挂着流式光标（历史气泡被 delta
        // 置成 streaming 后若该 item 的 completed 早已落地，只能在这里收敛）。
        const settled = readBuffer(threadId).map((m) => (m.streaming ? { ...m, streaming: false } : m));
        writeBuffer(threadId, settled);
        readReceipt.observeTurnCompletion(threadId, doneTurnId, status, c.connectionGeneration);
        clearThreadFlight(threadId);
        // 子代理：跑完清「运行中」标记（子线程不在 store.threads，下面主会话专属副作用一律跳过）。
        setOverlay((prev) =>
          prev.some((e) => e.threadId === threadId)
            ? prev.map((e) => (e.threadId === threadId ? { ...e, running: false } : e))
            : prev,
        );
        if (!isListedThread(threadId)) return;
        // 首轮完成 → 尝试生成 AI 标题（服务端自判阈值/是否已有名字，此处每线程仅发一次）。
        maybeRequestThreadTitle(threadId, doneTurnId);
        return;
      }
      if (n.method === "turn/failed") {
        const detail = field(p, "error") ?? p;
        reportTurnUnauthorized(threadId, detail);
        if (isSessionExpiredTurnError(detail) || isSessionExpiredTurnError(p)) {
          notifySessionExpired();
          clearThreadFlight(threadId);
          return;
        }
        const described = describeTurnError(detail);
        const detailed = JSON.stringify(detail).slice(0, 500);
        // 欠费判定同时看转写文案与结构化 JSON（上游业务码/欠费原文）。
        const insufficient = isInsufficientBalanceText(described);
        if (insufficient || isInsufficientBalanceText(detailed)) {
          pushInsufficientBalanceNotice(threadId, insufficient ? described : detailed);
        } else {
          pushSysErrorOnce(threadId, { key: `f:${Date.now()}`, role: "sys", text: `turn 失败: ${detailed}` });
        }
        clearThreadFlight(threadId);
        return;
      }
      if (n.method === "error") {
        const e = field(p, "error");
        const willRetry = field<boolean>(p, "willRetry", "will_retry") ?? false;
        const text = describeTurnError(e);
        if (willRetry) {
          upsertRetryNotice(threadId, `模型请求出错，正在重试：${text}`);
        } else {
          // 终态错误：先收敛重试态，再留一条终态记录。
          reportTurnUnauthorized(threadId, e);
          dismissRetryNotice(threadId);
          // 会话失效：交给全局登出流程跳登录，不再追加错误气泡。
          if (isSessionExpiredTurnError(e)) {
            notifySessionExpired();
            dismissTimeoutNotice(threadId);
            dismissRunningNotice(threadId);
            return;
          }
          if (isInsufficientBalanceText(text)) {
            pushInsufficientBalanceNotice(threadId, text);
          } else {
            pushSysErrorOnce(threadId, {
              key: `e:${Date.now()}`,
              role: "sys",
              text: `出错：${text}`,
            });
          }
        }
        dismissTimeoutNotice(threadId);
        dismissRunningNotice(threadId);
        armWatchdog(threadId);
        return;
      }
      if (n.method === "thread/name/updated") {
        // 标题生成落库 / 其他端改名：就地更新列表，免一次 thread/list 重拉。
        const newName = strField(p, "threadName", "thread_name");
        if (newName) updateThreadName(threadId, newName);
        return;
      }
      if (n.method === "thread/status/changed") {
        const st = field(p, "status");
        const idle = st === "idle" || (st && typeof st === "object" && (st as Record<string, unknown>).type === "idle");
        if (idle) {
          clearThreadFlight(threadId);
          if (isActive) setErr(null);
        }
      }
    });
    return off;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 粘底滚动：新内容/图片懒加载/折叠展开导致高度变化时，若用户仍在底部则用 rAF 置底；
  // 上翻看历史时不抢滚。ResizeObserver 补图片/字体导致的二次高度变化，避免“滑块动视图不动”。
  useEffect(() => {
    const el = msgsRef.current;
    if (!el) return;
    if (!stickRef.current) return;
    const id = requestAnimationFrame(() => {
      const target = msgsRef.current;
      if (target) target.scrollTop = target.scrollHeight;
    });
    return () => cancelAnimationFrame(id);
  }, [msgs]);
  useEffect(() => {
    const outer = msgsRef.current;
    if (!outer) return;
    const inner = outer.querySelector(".chat-page__stream-inner");
    if (!inner) return;
    const ro = new ResizeObserver(() => {
      if (!stickRef.current) return;
      outer.scrollTop = outer.scrollHeight;
    });
    ro.observe(inner);
    return () => ro.disconnect();
  }, []);

  // turnRunning 变化时不做计时：底部提示由真实事件驱动（turn/started→准备中，delta/item→思考中/调用工具中/回复中）。

  // Model catalog (once per workspace; cheap after first load).
  useEffect(() => {
    let cancelled = false;
    void fetchModels().then((r) => {
      if (cancelled) return;
      setModels(r.items.filter((m) => !m.hidden));
      // Adopt server default when the user hasn't picked one yet (picker id, gildata namespaced).
      const def = r.items.find((m) => m.isDefault);
      if (def && !useWebStore.getState().preferredModel) setPreferredModel(def.id);
    }).catch(() => undefined);
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [currentWorkspaceId]);

  // Picker id: existing threads carry bare `model` + `model_provider`, new threads use
  // the namespaced `preferredModel` (`gildata/<slug>`) split at startThread.
  const currentModel = activeThread?.model
    ? (activeThread.model_provider === "gildata" ? `gildata/${activeThread.model}` : activeThread.model)
    : (preferredModel ?? null);
  const threadTitle: string = (() => {
    // 渠道对话：已命名（初始化 xx小Q/用户改名）用名，无名兜底按平台显示 xx小Q（无归属只显示 `小Q`）；
    // 即使 activeThread 尚未进 store（跨工作区渠道线程），只要命中绑定表就显示 xx小Q。
    if (activeThreadId && activeThreadId in channelPlatformMap) {
      const named = activeThread?.name?.trim();
      if (named) return named;
      return channelDisplayName(channelPlatformMap[activeThreadId]);
    }
    return (
      activeThread?.name?.trim() ||
      activeThread?.preview?.trim() ||
      (activeThreadId ? `对话 ${activeThreadId.slice(0, 8)}` : "新对话")
    );
  })();
  const modelLabel =
    models.find((m) => m.id === currentModel || m.model === currentModel)?.displayName ||
    currentModel ||
    "默认模型";
  // 标题右侧占用率：used(实际窗口占用) / window(后端窗口，无则 1M)；无用量时显示 0%。
  const activeUsage = activeThreadId ? usageByThread[activeThreadId] : undefined;
  const effectiveUsed = activeUsage?.used ?? 0;
  const effectiveWindow = activeUsage?.window ?? DEFAULT_CONTEXT_WINDOW;
  const effectiveTotal = activeUsage?.total ?? 0;
  const usagePct =
    effectiveWindow > 0 && effectiveUsed > 0
      ? Math.max(1, Math.min(100, Math.round((effectiveUsed / effectiveWindow) * 100)))
      : 0;
  const usageTitle =
    effectiveTotal > effectiveUsed
      ? `上下文 ${effectiveUsed.toLocaleString()} / ${effectiveWindow.toLocaleString()} tokens（累计 ${effectiveTotal.toLocaleString()}）`
      : `上下文 ${effectiveUsed.toLocaleString()} / ${effectiveWindow.toLocaleString()} tokens`;

  async function onSwitchModel(pickerId: string) {
    if (!pickerId) return;
    const split = splitModelRef(pickerId);
    const bare = split.model ?? pickerId;
    if (!activeThreadId) {
      setPreferredModel(pickerId);
      return;
    }
    // `thread/settings/update` has no provider field: switching provider mid-thread
    // is unsupported by protocol. New gildata picks apply to new threads.
    const threadProvider = activeThread?.model_provider ?? null;
    if (split.provider && split.provider !== threadProvider) {
      setPreferredModel(pickerId);
      setErr("已记住偏好（新对话生效）：当前对话的供应商不可中途切换，请新建对话使用该模型。");
      return;
    }
    setSwitching(true);
    setErr(null);
    try {
      await setThreadSettings(activeThreadId, { model: bare });
      setPreferredModel(pickerId);
      updateThreadModel(activeThreadId, bare);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setSwitching(false);
    }
  }

  async function onUpdatePreset(presetId: string) {
    if (!activeThreadId) return;
    const next = permissionPresetById(presetId);
    const { sandboxPolicy, approvalPolicy } = presetToSettingsUpdate(next.id);
    setSwitching(true);
    setErr(null);
    try {
      await setThreadSettings(activeThreadId, { sandboxPolicy, approvalPolicy });
      setPreferredPreset(next.id);
      setPreferredSandbox(next.sandbox);
      setPreferredApprovalPolicy(next.approvalPolicy);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setSwitching(false);
    }
  }

  const presetItems = useMemo(
    () =>
      PERMISSION_PRESETS.map((p) => ({
        id: p.id,
        label: p.label,
        description: p.description,
        meta: p.meta,
      })),
    [],
  );
  const activePresetId = preferredPreset ?? legacyToPresetId(preferredSandbox, preferredApprovalPolicy);

  // Load persisted history whenever the active thread changes, merging with
  // any live buffered rows accumulated while this thread was in background.
  useEffect(() => {
    if (!activeThreadId) {
      setMsgs([]);
      return;
    }
    const threadId = activeThreadId;
    let cancelled = false;
    // 切会话即清钻取栈（等价源 `resetTaskDrilldown`）：覆盖层只属于打开它的那个主会话，
    // 否则会「看着 A 会话却停在 B 会话的子代理里」。同一会话刷新历史时不动栈。
    setOverlay([]);
    const buffered = readBuffer(threadId);
    if (buffered.length > 0) {
      setMsgs([...buffered]);
    } else {
      setMsgs([]);
    }
    setErr(null);
    // 切线程只恢复该线程自己的状态：运行中线程缺 phase 时默认准备中，已有后台推进的 phase（如回复中）不再重置。
    if (busyRef.current.has(threadId)) {
      markRunning(threadId);
      setTurnPhaseByThread((prev) => (prev[threadId] ? prev : { ...prev, [threadId]: "准备中" }));
    }
    const pending: { item: Record<string, unknown>; turnId: string | null }[] = [];
    hydratingRepliesRef.current.set(threadId, pending);
    // 先订阅，再读历史。重开一轮进行中的对话时，用历史用户项识别自动化来源。
    const startedAt = performance.now();
    void Promise.all([resumeThread(threadId), readConversationReadState(threadId)]).then(async ([, receipt]) => {
      if (cancelled) return;
      const { turns, live } = await readThreadHistory(threadId);
      if (cancelled) return;
      const loaded = turns.flatMap(renderHistoryTurn);
      // 合并口径（去重三件套，见 02-web-map「关键行为」）：
      // ① 同一 itemId：历史与实时流是同一件东西 → 落回同一条气泡（历史键优先，正文取更完整的一份）；
      // ② 本地乐观用户气泡（无 itemId）：按同文案出现次数与历史抵消，避免服务端回显再来一条；
      // ③ 重复文案的系统提示：同文本只留一条，避免每次打开对话都堆一条。
      const liveBuf = readBuffer(threadId);
      const keyByItem = new Map<string, string>();
      const userTextLeft = new Map<string, number>();
      const sysTexts = new Set<string>();
      for (const m of loaded) {
        if (m.itemId) keyByItem.set(m.itemId, m.key);
        if (m.role === "user") userTextLeft.set(m.text, (userTextLeft.get(m.text) ?? 0) + 1);
        if (m.role === "sys") sysTexts.add(m.text);
      }
      const merged = loaded.map((m) => ({ ...m }));
      const indexByKey = new Map<string, number>();
      merged.forEach((m, i) => indexByKey.set(m.key, i));
      const extra: ChatMsg[] = [];
      for (const m of liveBuf) {
        if (m.itemId) {
          const historyKey = keyByItem.get(m.itemId);
          const at = historyKey ? indexByKey.get(historyKey) : undefined;
          if (at !== undefined) {
            const cur = merged[at];
            merged[at] = {
              ...cur,
              ...mergeMessageText(cur, m),
            };
            continue;
          }
          keyByItem.set(m.itemId, m.key);
          indexByKey.set(m.key, merged.length + extra.length);
          extra.push(m);
          continue;
        }
        if (m.role === "user") {
          const left = userTextLeft.get(m.text) ?? 0;
          if (left > 0) {
            userTextLeft.set(m.text, left - 1);
            continue;
          }
          extra.push(m);
          continue;
        }
        if (m.role === "sys") {
          if (sysTexts.has(m.text)) continue;
          sysTexts.add(m.text);
        }
        extra.push(m);
      }
      const mergedAll = [...merged, ...extra];
      // 已登记的历史键 → 后续 delta/completed 继续追加到历史那条气泡上，不再各建一条。
      let perThread = streamKeysRef.current.get(threadId);
      if (!perThread) {
        perThread = new Map();
        streamKeysRef.current.set(threadId, perThread);
      }
      for (const [itemId, key] of keyByItem) perThread.set(itemId, key);
      if (turns.some((t) => t.status === "inProgress")) {
        markRunning(threadId);
      } else {
        // 终态自愈：历史已无 inProgress，旧瞬态提示（超时/进行中/重试）不得残留。
        // 有 live 在途（busy）时保留当前轮的重试态，只清超时与进行中；无在途则连 running/sending 一起收敛，避免“都没有作业也显示”。
        const liveBusy = busyRef.current.has(threadId);
        const timeoutKey = `timeout:${threadId}`;
        const runningKey = `r:${threadId}`;
        const retryKey = `retry:${threadId}`;
        for (let i = mergedAll.length - 1; i >= 0; i--) {
          const k = mergedAll[i].key;
          if (k === timeoutKey || k === runningKey) {
            mergedAll.splice(i, 1);
            continue;
          }
          if (!liveBusy && (k === retryKey || (k.startsWith("e:") && mergedAll[i].text.startsWith("模型请求出错，正在重试")))) {
            mergedAll.splice(i, 1);
          }
        }
        if (!busyRef.current.has(threadId)) {
          const staleWd = watchdogRef.current.get(threadId);
          if (staleWd) {
            clearTimeout(staleWd);
            watchdogRef.current.delete(threadId);
          }
          // 历史已终态且无在途：收敛残留的 running/sending，避免“都没有作业也显示”。
          if (!liveBusy) {
            unmarkRunning(threadId);
            unmarkSending(threadId);
          }
        }
      }
      if (cancelled) return;
      const stillActive = useWebStore.getState().activeThreadId === threadId;
      buffersRef.current.set(threadId, mergedAll);
      if (stillActive) {
        setMsgs([...mergedAll]);
        // 历史自愈后的 running 镜像：有在途才保留，无在途上面已 unmark，这里只补 phase 缺省。
        if (busyRef.current.has(threadId)) {
          markRunning(threadId);
          setTurnPhaseByThread((prev) => (prev[threadId] ? prev : { ...prev, [threadId]: "准备中" }));
        }
        if (live) readReceipt.observeHistory(threadId, turns, receipt, startedAt);
      }
      hydratingRepliesRef.current.delete(threadId);
      for (const { item, turnId } of pending) finalizeItem(threadId, item, turnId);
    });
    return () => {
      cancelled = true;
      if (hydratingRepliesRef.current.get(threadId) === pending) hydratingRepliesRef.current.delete(threadId);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeThreadId]);

  async function sendText(raw: string) {
    const text = raw.trim();
    if (!text || !activeThreadId || sendingHere) return;
    const threadId = activeThreadId;
    const finishSend = useWebStore.getState().beginThreadSend(threadId);
    markSending(threadId);
    setErr(null);
    lastUserTextRef.current.set(threadId, text);
    turnRefByThread.current.set(threadId, null);
    // 本地回显保留原始标签，气泡按元数据渲染 skill chip 块；发送仍走原始 text。
    pushToThread(threadId, { key: `u:${Date.now()}`, role: "user", text, atMs: Date.now() });
    markRunning(threadId);
    setThreadPhase(threadId, "准备中");
    // Safety net: model backends can stall; surface it but keep 停止 available.
    // The global subscription stays so a late reply still renders.
    // Sliding window: any server progress re-arms; stale notice is dismissed.
    dismissTransientNotices(threadId);
    armWatchdog(threadId);
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      // 握手幂等（并发去重），已握手直接复用。
      if (!c.handshaken) {
        if (!c.connected) await c.connect();
        await c.initialize();
      }
      await c.turnStart(threadId, text);
      finishSend(null);
    } catch (e) {
      finishSend("failed");
      if (lastUserTextRef.current.get(threadId) === text) lastUserTextRef.current.delete(threadId);
      clearWatchdog(threadId);
      dismissTransientNotices(threadId);
      unmarkRunning(threadId);
      unmarkSending(threadId);
      // 后台线程发送失败不污染当前视图的 err；只有当前线程才提示。
      if (activeRef.current === threadId) {
        setErr(e instanceof Error ? e.message : String(e));
      }
      pushToThread(threadId, { key: `e:${Date.now()}`, role: "sys", text: "未连接 app-server，已按 mock 发送（无真实回复）." });
    }
  }

  async function interrupt() {
    if (!activeThreadId) return;
    const threadId = activeThreadId;
    try {
      const c = getWsClient(XIAOQ_WS_URL);
      // turn/interrupt requires the turn id; resolve it when unknown.
      let tid = turnRefByThread.current.get(threadId) ?? null;
      if (!tid) {
        const { turns } = await readThreadHistory(threadId);
        tid = turns.filter((t) => t.status === "inProgress").map((t) => t.id).pop() ?? null;
      }
      if (!tid) {
        dismissTransientNotices(threadId);
        clearWatchdog(threadId);
        if (!busyRef.current.has(threadId)) {
          unmarkSending(threadId);
          unmarkRunning(threadId);
        }
        return;
      }
      await c.turnInterrupt(threadId, tid);
      dismissTimeoutNotice(threadId);
      armWatchdog(threadId);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      // Don't force-clear here: the server's turn/completed|idle will clear
      // via the global handler. Only clear the local send spinner; keep the
      // running indicator until the server confirms.
      unmarkSending(threadId);
    }
  }

  // Hooks 必须全部在 early return 之前：`rounds/roundPanels` 曾落在 `if (!ws)/if (!activeThreadId)`
  // 之后，空工作区→有工作区时凭空多出 2 个 Hook 直接白屏（Rules of Hooks）。
  // 分享模式轮次（打开分享模式才配对，避免每轮消息都重算）。
  // 终态门控：turn 运行中仅保留复制，TTS 隐藏；每轮最后一个agent才显示按钮（turnRunning 已按当前线程派生，见顶部）。
  const firstInput = msgs.find((message) => message.role === "user" || message.cronRun);
  // 任务也能绑定已有的人工会话，只有专用任务会话才改写首屏展示。
  const isCronConversation = activeThread?.threadSource === "cron" || !!firstInput?.cronRun;
  const initialCronQuestion = isCronConversation
    ? msgs.find((message) => message.cronRun?.question)?.cronRun?.question
    : undefined;
  const rounds = useMemo(() => groupChatRounds(msgs, isCronConversation), [msgs, isCronConversation]);
  // 分享选中态直接挂在展示轮次下标上（与 roundPanels 同一下标，原项目 share-round--selected 同位）。

  /** 关闭结果图并释放对象 URL（防长图 Blob 常驻内存）。 */
  function closeShareImage() {
    if (shareObjectUrlRef.current) {
      URL.revokeObjectURL(shareObjectUrlRef.current);
      shareObjectUrlRef.current = null;
    }
    setShareImageUrl(null);
    setShareImageBlob(null);
  }

  /** 进分享模式：先探活，不支持的系统直接提示，不建 job。传 index 则预选该轮（对标源点气泡分享按钮）。 */
  async function enterShareMode(presetIndex?: number) {
    if (turnRunning || shareMode) return;
    setErr(null);
    try {
      const cap = await fetchShareCapability();
      if (!cap.supported) {
        setErr(cap.reason || "当前系统不支持对话分享截图");
        return;
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      return;
    }
    const total = rounds.length;
    setShareSelected(new Set(total > 0 ? [presetIndex ?? total - 1] : []));
    closeShareImage();
    setShareMode(true);
  }

  function exitShareMode() {
    setShareMode(false);
    setShareSelected(new Set());
  }

  // 切换对话时退出分享状态：清模式/选中/结果图（防旧图残留串到新对话）。
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(() => {
    setShareMode(false);
    setShareSelected(new Set());
    if (shareObjectUrlRef.current) {
      URL.revokeObjectURL(shareObjectUrlRef.current);
      shareObjectUrlRef.current = null;
    }
    setShareImageUrl(null);
    setShareImageBlob(null);
  }, [activeThreadId]);

  function toggleShareRound(index: number) {
    setShareSelected((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }

  function toggleShareAll() {
    const total = rounds.length;
    const all = Array.from({ length: total }, (_, i) => i);
    setShareSelected((prev) => (prev.size === all.length && all.length > 0 ? new Set() : new Set(all)));
  }

  /** 生成分享长图：选中展示轮次 → 取最终结论 user+agent → 建 job → 轮询 → 取 PNG。 */
  async function generateShare() {
    const picked = rounds
      .map((r, idx) => ({ r, idx }))
      .filter(({ idx }) => shareSelected.has(idx))
      .map(({ r }) => msgsToShareInput(r.msgs))
      .filter((input) => input.userText || input.assistantText);
    if (picked.length === 0 || shareGenerating) return;
    setShareGenerating(true);
    setErr(null);
    try {
      const { blob } = await generateSharePng({
        assistantName: "小Q",
        dateTimestamp: Date.now(),
        rounds: picked.map(({ userText, assistantText, userImages, assistantImages }) => ({
          userText,
          assistantText,
          userImages,
          assistantImages,
        })),
      });
      closeShareImage();
      const url = URL.createObjectURL(blob);
      shareObjectUrlRef.current = url;
      setShareImageBlob(blob);
      setShareFileName(`share-${(activeThreadId ?? "chat").slice(0, 8)}-${Date.now()}.png`);
      setShareImageUrl(url);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setShareGenerating(false);
    }
  }

  function downloadShare() {
    if (!shareImageUrl) return;
    const a = document.createElement("a");
    a.href = shareImageUrl;
    a.download = shareFileName || "share.png";
    document.body.appendChild(a);
    a.click();
    a.remove();
  }

  // Product cards come only from report_artifacts: per-round collect + latest-round-wins dedup.
  const roundPanels = useMemo(() => {
    const allowsArtifacts = rounds.map(({ run, monitorResult }) => run?.kind !== "monitor" || monitorResult === "hit");
    const perRoundPaths: Set<string>[] = rounds.map((r, i) => {
      return allowsArtifacts[i] ? collectSessionArtifacts(r.msgs, ws?.cwd) : new Set<string>();
    });
    // 运行中轮不参与“最新轮抢占”：它的 path 不应把老轮已展示的卡片顶掉；
    // 老轮常显，运行轮隐藏，终态后运行轮变普通轮自动出现（统一最后一步一起拿）。
    const lastIdx = rounds.length - 1;
    const isRunningRound = (idx: number) => turnRunning && idx === lastIdx;
    const latestIdxByPath = new Map<string, number>();
    perRoundPaths.forEach((set, idx) => {
      if (isRunningRound(idx)) return;
      for (const p of set) latestIdxByPath.set(p, idx);
    });
    return rounds.map((r, idx) => {
      const paths = [...perRoundPaths[idx]].filter((p) => latestIdxByPath.get(p) === idx);
      return { round: r, paths, isRunning: isRunningRound(idx) };
    });
  }, [rounds, ws?.cwd, turnRunning]);

  const scope = useMemo(() => ws && activeThreadId
    ? { workspace: ws.id, thread: activeThreadId } : null, [ws?.id, activeThreadId]);
  const files = useMemo(() => roundPanels.flatMap((r) => r.paths), [roundPanels]);
  useEffect(() => {
    if (scope) syncFiles(scope, files);
  }, [scope, files]);
  useEffect(() => () => {
    if (scope) void leave(scope);
  }, [scope]);
  const previewArtifact = (path: string) => {
    if (scope) void show(scope, files, path);
  };

  if (!ws) {
    return <ChatPlaceholder text="请先在左侧新建或选择工作区，再开始对话。" />;
  }
  if (!activeThreadId) {
    return <ChatPlaceholder text={`新建对话后即可开始聊天（当前工作区：${ws.cwd}）`} />;
  }

  return (
    <div className="home-task chat-page">
      <div className="home-task__bg" aria-hidden="true">
        <div className="home-task__bg-image" />
        <div className="home-task__bg-decor" />
      </div>

      <div className="chat-page__shell">
        <header className="chat-page__head">
          <div className="chat-page__identity">
            <img
              className="chat-page__avatar"
              src="/figma/home-robot-5be94d.png"
              alt=""
              aria-hidden="true"
            />
            <div className="chat-page__titles">
              <h1 className="chat-page__title" title={threadTitle}>
                {threadTitle}
              </h1>
              <div className="chat-page__meta">
                <span className="chat-page__workspace">{ws.name}</span>
                <span className="chat-page__sep" aria-hidden="true">·</span>
                <span className="chat-page__cwd" title={ws.cwd}>{ws.cwd}</span>
                <span className="chat-page__sep" aria-hidden="true">·</span>
                <span className="chat-page__model" title="当前模型（可在输入框左下角切换）">
                  {modelLabel}
                </span>
              </div>
            </div>
          </div>
          <div className="chat-page__actions">
            <span className="chat-page__usage" title={usageTitle}>
              <span className="chat-page__usage-text">{`上下文 ${usagePct}%`}</span>
              <span className="chat-page__usage-bar" aria-hidden="true">
                <i style={{ width: `${usagePct}%` }} />
              </span>
            </span>
          </div>
        </header>

        <div className="chat-page__main">
        <div
          className="chat-page__stream"
          ref={msgsRef}
          onScroll={(e) => {
            const el = e.currentTarget;
            stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
            handleQueryScroll();
          }}
        >
          <div className="chat-page__stream-inner">
            {initialCronQuestion && (
              <MessageBubble
                key={activeThreadId}
                m={{ key: `cron-question:${activeThreadId}`, role: "user", text: initialCronQuestion }}
                senderName="任务提问"
              />
            )}
            {msgs.length === 0 && !sendingHere && (
              <section className="chat-page__welcome">
                <section className="home-task__greeting">
                  <img
                    className="home-task__avatar"
                    src="/figma/home-robot-5be94d.png"
                    alt=""
                    aria-hidden="true"
                    loading="eager"
                    decoding="async"
                  />
                  <h2 className="home-task__greeting-text">
                    您好，我是小Q，今天想研究点什么？我陪你理清思路
                  </h2>
                </section>
                <p className="chat-page__welcome-sub">
                  当前对话还没有消息，在下方输入问题开始吧。
                </p>
              </section>
            )}
            {roundPanels.map((rp, roundIdx) => {
              const latestMiss = isCronConversation && rp.round.monitorResult === "miss";
              const roundKey = latestMiss ? `monitor-miss:${activeThreadId}` : rp.round.msgs[0].key;
              const isSelectedRound = shareMode && shareSelected.has(roundIdx);
              // 分享只取最终结论：本轮最后一条 user + 最后一条 agent，其余中间对话不框选不进图。
              let lastUserMsg: (typeof rp.round.msgs)[number] | undefined;
              for (let i = rp.round.msgs.length - 1; i >= 0; i -= 1) {
                if (rp.round.msgs[i].role === "user") {
                  lastUserMsg = rp.round.msgs[i];
                  break;
                }
              }
              return (
                <div
                  key={roundKey}
                  className={`chat-round${shareMode ? " share-round" : ""}`}
                >
                  {shareMode && (
                    <label className="share-checkbox" title="选择该轮进入分享图">
                      <input
                        type="checkbox"
                        checked={isSelectedRound}
                        onChange={() => toggleShareRound(roundIdx)}
                        aria-label={`选择第 ${roundIdx + 1} 轮`}
                      />
                    </label>
                  )}
                  {rp.round.msgs.map((m) => {
                    const isLastAgent = m === rp.round.lastAgent;
                    const isLastUser = lastUserMsg !== undefined && m === lastUserMsg;
                    // 最终结论才框选：最后一条发送对话 + 最后一条回复对话。
                    const isShareFinal = isLastUser || isLastAgent;
                    const taskRunMarker = isCronConversation ? m.cronRun : undefined;
                    // 时间只在结果页脚显示，尚无结果时保留运行来源。
                    if (taskRunMarker && rp.round.lastAgent && !rp.isRunning) return null;
                    const bubble = (
                      <MsgBubble
                        key={latestMiss && isLastAgent ? "monitor-result" : m.key}
                        m={taskRunMarker ? { ...m, cronRun: { ...taskRunMarker, startedAtMs: undefined } } : m}
                        running={turnRunning}
                        runAtMs={isCronConversation && isLastAgent ? rp.round.run?.startedAtMs : undefined}
                        hideAll={m.role === "agent" && !isLastAgent}
                        onOpenChild={openChildThread}
                        rootThreadId={activeThreadId}
                        onShare={
                          !shareMode && isLastAgent && !rp.isRunning && !turnRunning
                            ? () => void enterShareMode(roundIdx)
                            : undefined
                        }
                        footerExtra={
                          rp.paths.length > 0 && isLastAgent ? (
                            <SessionFilesPanel paths={rp.paths} onPreview={previewArtifact} />
                          ) : undefined
                        }
                      />
                    );
                    // 非最终结论的中间对话不包框选容器，直接渲染防误框。
                    if (!isShareFinal) return bubble;
                    return (
                      <div
                        key={latestMiss && isLastAgent ? `share-${m.key}` : `share-wrap-${m.key}`}
                        className={`share-final${isSelectedRound ? " share-final--selected" : ""}`}
                      >
                        {bubble}
                      </div>
                    );
                  })}
                  {rp.paths.length > 0 && !rp.round.lastAgent && (
                    <SessionFilesPanel paths={rp.paths} onPreview={previewArtifact} />
                  )}
                </div>
              );
            })}
            {turnRunning && (
              <div className="chat-page__typing" role="status" aria-live="polite">
                <span className="chat-page__typing-dots" aria-hidden="true">
                  <i />
                  <i />
                  <i />
                </span>
                <span>agent {turnPhase}…</span>
              </div>
            )}
          </div>
        </div>
          {/* 右侧对话定位：用户提问目录（≥2 条才显，点击 instant 跳转，滚动中线高亮）。 */}
          <QueryIndex queries={queryQueries} activeKey={queryActiveKey} onJump={scrollToQuery} />
        </div>

        {/* 分享底栏：分享模式才显，盖住输入区防 turn 中途插入打乱轮次。 */}
        {shareMode && (
          <ShareBar
            total={roundPanels.length}
            selected={shareSelected}
            generating={shareGenerating}
            onToggle={toggleShareRound}
            onToggleAll={toggleShareAll}
            onGenerate={() => void generateShare()}
            onCancel={exitShareMode}
          />
        )}

        <div className="chat-page__dock">
          <div className="chat-page__dock-inner">
            {err && <div className="chat-page__error">{err}</div>}
            <Composer
              model={currentModel}
              onModelChange={(m) => void onSwitchModel(m)}
              onSend={(t) => void sendText(t)}
              running={turnRunning}
              onInterrupt={() => void interrupt()}
            />
            <div className="chat-page__foot">
              <span className="chat-page__disclaimer">内容由 AI 生成，仅供参考</span>
              <div className="chat-page__settings">
                <span
                  className="chat-page__setting-label"
                  title={`权限等级决定工具面与弹窗：工作区信任=越界才确认；自动审批=非高危自动放行。当前：${permissionPresetById(activePresetId).label}`}
                >
                  权限等级
                  <DropdownSelect
                    items={presetItems}
                    value={activePresetId}
                    disabled={switching || !activeThreadId}
                    panelWidth="360px"
                    searchable={false}
                    onChange={(d) => void onUpdatePreset(d.value)}
                  />
                </span>
              </div>
            </div>
          </div>
        </div>

        {/* 子代理运行过程覆盖层：只盖住消息区 + 输入卡（顶部会话栏与左侧列表保持可见可操作）。
            打开期间主会话消息/输入仍在 DOM 中，关闭即原样恢复，不重拉、不丢状态。
            导航只有面包屑：点「‹ 主会话」退出，点前序子代理层回跳该层。 */}
        {overlay.length > 0 && (
          <ThreadOverlay
            entries={overlay}
            rootTitle={threadTitle}
            onJumpTo={(depth) => setOverlay((prev) => prev.slice(0, Math.max(1, depth + 1)))}
            onClose={closeOverlay}
            onRetry={(id) => void loadOverlayHistory(id)}
            onOpenChild={openChildThread}
            rootThreadId={activeThreadId}
          />
        )}
        {/* 分享结果弹窗：公用 Modal + 复制图片/下载 PNG，关闭即释放。 */}
        {shareImageUrl && (
          <ShareResultModal
            dataUrl={shareImageUrl}
            fileName={shareFileName}
            blob={shareImageBlob}
            onDownload={downloadShare}
            onClose={closeShareImage}
          />
        )}
      </div>
    </div>
  );
}
