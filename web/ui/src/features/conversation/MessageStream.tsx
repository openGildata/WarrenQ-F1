// 消息渲染层（从 pages/chat/ChatView.tsx 抽出）：思考卡 / 工具卡 / 统一气泡分发。
// 抽出原因：ChatView（主会话）与 features/conversation/ThreadOverlay（子代理钻取覆盖层）
// 必须用同一套渲染口径，避免两处各写一份导致样式与状态语义漂移。
// 只做展示：不读 store、不连 WS、无副作用，入参全部经 props 注入。
import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { BubbleImages, formatChatTimestamp, MessageBubble } from "./MessageBubble";
import type { ChatMsg } from "../../api/items";
import { InsufficientBalanceNotice } from "./InsufficientBalanceNotice";
import { isInsufficientBalanceText } from "../../shared/lib/balanceError";

/** 工具/思考统一描边图标（替代 emoji，保证深浅色与字号层级一致，currentColor 继承）。 */
function ToolGlyph({ kind }: { kind?: string }): React.JSX.Element {
  const common = {
    width: 14,
    height: 14,
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.4,
    strokeLinecap: "round",
    strokeLinejoin: "round",
  } as const;
  switch (kind) {
    case "commandExecution":
      return (
        <svg {...common} aria-hidden="true">
          <rect x="1.5" y="3.5" width="13" height="9" rx="2" />
          <path d="M4.5 7l2 1.5-2 1.5M8 10.5h3" />
        </svg>
      );
    case "fileChange":
      return (
        <svg {...common} aria-hidden="true">
          <path d="M4 1.8h5.5L12.5 5v9.2H4z" />
          <path d="M9.3 1.8V5H12.5M6 8.2h4M6 10.4h4" />
        </svg>
      );
    case "mcpToolCall":
    case "dynamicToolCall":
      return (
        <svg {...common} aria-hidden="true">
          <path d="M8 2v3M8 11v3M2 8h3M11 8h3" />
          <circle cx="8" cy="8" r="2.2" />
        </svg>
      );
    case "webSearch":
      return (
        <svg {...common} aria-hidden="true">
          <circle cx="7" cy="7" r="4.2" />
          <path d="M10.2 10.2L14 14" />
        </svg>
      );
    case "reasoning":
      return (
        <svg {...common} aria-hidden="true">
          <path d="M7 4.2c.3 2.3 1.2 3.4 3.8 3.8-2.6.4-3.5 1.5-3.8 4-.3-2.5-1.2-3.6-3.8-4 2.6-.4 3.5-1.5 3.8-3.8z" />
          <path d="M12.2 1.8c.15 1 .6 1.45 1.5 1.6-.9.15-1.35.6-1.5 1.6-.15-1-.6-1.45-1.5-1.6.9-.15 1.35-.6 1.5-1.6z" />
        </svg>
      );
    default:
      return (
        <svg {...common} aria-hidden="true">
          <circle cx="8" cy="8" r="2" />
          <path d="M8 1.8v2M8 12.2v2M1.8 8h2M12.2 8h2M3.6 3.6l1.4 1.4M11 11l1.4 1.4M12.4 3.6L11 5M5 11l-1.4 1.4" />
        </svg>
      );
  }
}

function statusClass(status?: string | null): string {
  const s = (status ?? "").toLowerCase();
  if (!s) return "";
  if (s.includes("fail") || s.includes("error") || s.includes("denied") || s.includes("decline"))
    return "fail";
  if (s.includes("complete") || s.includes("success") || s.includes("approved") || s.includes("accept"))
    return "ok";
  if (s.includes("progress") || s.includes("running") || s.includes("in_progress")) return "run";
  return "";
}

function statusText(status?: string | null): string | null {
  if (!status) return null;
  const s = status.toLowerCase();
  if (s === "completed" || s === "success" || s === "succeeded") return "完成";
  if (s === "failed" || s === "failure" || s === "error") return "失败";
  if (s === "inprogress" || s === "in_progress" || s === "in-progress" || s === "running") return "执行中";
  if (s === "declined" || s === "denied") return "已拒绝";
  if (s === "cancelled" || s === "canceled") return "已取消";
  if (s === "approved") return "已通过";
  if (s === "pending" || s === "queued") return "等待中";
  return status;
}

function isFailedStatus(status?: string | null): boolean {
  return statusClass(status) === "fail";
}

function ToolCopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (timer.current) window.clearTimeout(timer.current);
    },
    [],
  );
  if (!text) return null;
  return (
    <button
      type="button"
      className="chat-tool__copy"
      title={copied ? "已复制" : "复制输出"}
      aria-label={copied ? "已复制" : "复制输出"}
      onClick={(e) => {
        e.stopPropagation();
        void navigator.clipboard
          ?.writeText(text)
          .then(() => {
            setCopied(true);
            timer.current = window.setTimeout(() => setCopied(false), 1500);
          })
          .catch(() => {
            setCopied(false);
          });
      }}
    >
      {copied ? "已复制" : "复制"}
    </button>
  );
}

function ThinkingBubble({ m }: { m: ChatMsg }) {
  const preview = m.text.split("\n")[0].slice(0, 80);
  const bodyRef = useRef<HTMLPreElement | null>(null);
  // 流式时内部跟随到底：只在展开且流式时生效，不抢用户手动上翻（body 内 24px 容差）。
  useEffect(() => {
    if (!m.streaming) return;
    const el = bodyRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    if (!nearBottom && el.scrollTop > 0) return;
    const id = requestAnimationFrame(() => {
      const target = bodyRef.current;
      if (target) target.scrollTop = target.scrollHeight;
    });
    return () => cancelAnimationFrame(id);
  }, [m.text, m.streaming]);
  return (
    <details
      className={`chat-tool chat-tool--thinking${m.streaming ? " is-streaming" : ""}`}
      open={m.streaming ? true : undefined}
    >
      <summary className="chat-tool__head">
        <span className="chat-tool__icon" aria-hidden="true">
          <ToolGlyph kind="reasoning" />
        </span>
        <span className="chat-tool__title">{m.title ?? "思考过程"}</span>
        {m.streaming ? (
          <span className="chat-tool__live">思考中…</span>
        ) : (
          <span className="chat-tool__meta">
            {preview && preview !== m.text ? ` · ${preview}…` : ""} · {m.text.length} 字
          </span>
        )}
      </summary>
      <div className="chat-tool__body-wrap">
        <pre ref={bodyRef} className="chat-tool__body">
          {m.text}
          {m.streaming ? "▍" : ""}
        </pre>
        {!m.streaming && m.text ? (
          <div className="chat-tool__body-foot">
            <ToolCopyButton text={m.text} />
          </div>
        ) : null}
      </div>
    </details>
  );
}

/** 钻取回调：`(子线程 id, 展示标题) => void`。由宿主（ChatView / 覆盖层）注入，本层不关心怎么打开。 */
export type OpenChildHandler = (threadId: string, title: string) => void;

function ToolBubble({
  m,
  onOpenChild,
  rootThreadId,
}: {
  m: ChatMsg;
  onOpenChild?: OpenChildHandler;
  /** 主会话线程 id：钻取目标等于它时不渲染钻取按钮（子→主联系卡只展示）。 */
  rootThreadId?: string | null;
}) {
  const st = statusText(m.status);
  const failed = isFailedStatus(m.status);
  // 子代理可钻取：协议侧 `collabAgentToolCall.receiverThreadIds` / `subAgentActivity.agentThreadId`
  // 经 api/items.ts 落到 ChatMsg.linkThreadId。有 id 才渲染按钮，无 id（老记录/非协作工具）一字不多。
  // 目标是主会话本身时不渲染：子→主的 send_message 卡 receiverThreadIds[0] 即主线程 id，
  // 钻进去会把主会话当子层级嵌套进面包屑（items 层 subAgentActivity 已按 agentPath=/root 拦一遍，
  // 这里按 threadId 再兜底 collabAgentToolCall 卡）。
  const childId = m.linkThreadId && m.linkThreadId !== rootThreadId ? m.linkThreadId : undefined;
  const childTitle = m.linkTitle || m.title || childId || "";
  const bodyRef = useRef<HTMLPreElement | null>(null);
  // 工具流式输出同样内部跟随，失败默认展开方便定位。
  useEffect(() => {
    if (!m.streaming) return;
    const el = bodyRef.current;
    if (!el) return;
    const id = requestAnimationFrame(() => {
      const target = bodyRef.current;
      if (target) target.scrollTop = target.scrollHeight;
    });
    return () => cancelAnimationFrame(id);
  }, [m.text, m.streaming]);
  // 失败默认折叠：仅流式时展开，失败靠红边 + 失败 pill 提示，点开再看输出。
  return (
    <details
      className={`chat-tool chat-tool--tool${m.streaming ? " is-streaming" : ""}${failed ? " is-failed" : ""}`}
      open={m.streaming ? true : undefined}
    >
      <summary className="chat-tool__head">
        <span className="chat-tool__icon" aria-hidden="true">
          <ToolGlyph kind={m.kind} />
        </span>
        <span className="chat-tool__title" title={m.title}>
          {m.title ?? m.kind ?? "工具调用"}
        </span>
        {m.streaming ? (
          <span className="chat-tool__pill run">执行中…</span>
        ) : (
          st && <span className={`chat-tool__pill ${statusClass(m.status)}`}>{st}</span>
        )}
        {childId ? (
          <button
            type="button"
            className="chat-tool__drill"
            title={`查看该子代理的运行过程（${childTitle}）`}
            aria-label="查看子代理运行过程"
            onClick={(e) => {
              // 卡在 <details>/<summary> 内：不阻止冒泡会连带折叠展开/收起。
              e.preventDefault();
              e.stopPropagation();
              onOpenChild?.(childId, childTitle);
            }}
          >
            查看运行过程 ›
          </button>
        ) : null}
      </summary>
      {<BubbleImages images={m.images} />}
      <div className="chat-tool__body-wrap">
        <pre ref={bodyRef} className="chat-tool__body">
          {m.text}
          {m.streaming ? "▍" : ""}
        </pre>
        {!m.streaming && m.text ? (
          <div className="chat-tool__body-foot">
            <ToolCopyButton text={m.text} />
          </div>
        ) : null}
      </div>
    </details>
  );
}

const CRON_RUN_LABELS = {
  scheduled: "自动调度",
  test: "测试运行",
  manual: "手动运行",
  legacy: "定时运行",
};

export function MsgBubble({
  m,
  running,
  hideAll,
  footerExtra,
  onOpenChild,
  rootThreadId,
  runAtMs,
  onShare,
}: {
  m: ChatMsg;
  running?: boolean;
  hideAll?: boolean;
  footerExtra?: ReactNode;
  onOpenChild?: OpenChildHandler;
  /** 主会话线程 id，透传给 ToolBubble 拦截「子→主」钻取按钮。 */
  rootThreadId?: string | null;
  runAtMs?: number;
  onShare?: () => void;
}) {
  if (m.role === "thinking") return <ThinkingBubble m={m} />;
  if (m.role === "tool") return <ToolBubble m={m} onOpenChild={onOpenChild} rootThreadId={rootThreadId} />;
  if (m.cronRun) {
    const { trigger, startedAtMs } = m.cronRun;
    return (
      <div className="chat-cron-run">
        <span>{CRON_RUN_LABELS[trigger]}</span>
        {startedAtMs != null && (
          <time dateTime={new Date(startedAtMs).toISOString()}>{formatChatTimestamp(startedAtMs)}</time>
        )}
      </div>
    );
  }
  if (m.role === "sys") {
    // 聚粒不足：余额文案转富提示（含“去充值”，与用量管理同跳转）；其余维持纯文本。
    if (isInsufficientBalanceText(m.text)) return <InsufficientBalanceNotice text={m.text} />;
    return <div className="chat-page__sys">{m.text}</div>;
  }
  // 本轮产物卡片和运行时间挂到每轮最后一个 agent 的 footer 上。
  return <MessageBubble m={m} running={running} hideAll={hideAll} footerExtra={footerExtra} runAtMs={runAtMs} onShare={onShare} />;
}
