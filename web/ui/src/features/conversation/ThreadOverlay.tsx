// 子代理运行过程覆盖层（页内钻取，不走路由、不改 URL）。
//
// 对源项目（openclaw `views/home/task/task-drilldown.ts` + `task-drilldown-controller`）的 React 等价实现：
// - 栈结构：`entries = [子代理, 孙代理, ...]`（不含主会话，栈顶为当前展示层）；
// - 数据：历史来自 `thread/read {includeTurns}`，实时来自宿主传入的 buffer（ChatView 的通知订阅
//   已按 threadId 分桶写入子线程 item，这里只负责渲染，不再自己拉流）；
// - 只读：不提供输入框，不写任何 thread 状态（`thread/resume` 由宿主打开时兜底 attach）；
// - 返回：唯一入口是面包屑——点「主会话」退出覆盖层，点前序子代理层回跳该层；
//   另有 `Esc` 一次退出（键盘快捷，不占视觉位置）。
import { useEffect, useMemo, useRef } from "react";
import type { ChatMsg } from "../../api/items";
import { MsgBubble } from "./MessageStream";
import { QueryIndex } from "./QueryIndex";
import { useQueryIndexSync } from "./useQueryIndexSync";

/** 一层钻取视图。`status` 只表达该层历史拉取进度，运行态由 `running` 单独给。 */
export interface OverlayEntry {
  threadId: string;
  /** 面包屑/标题展示名（工具卡标题或子线程 preview）。 */
  title: string;
  msgs: ChatMsg[];
  status: "loading" | "ok" | "error";
  error?: string;
  /** 该子线程服务端仍在跑（来自 turn/started|completed 的 busy 集合）。 */
  running?: boolean;
}

export interface ThreadOverlayProps {
  /** 钻取栈，栈顶为当前展示层。空数组不渲染。 */
  entries: OverlayEntry[];
  /** 主会话标题（面包屑首项）。 */
  rootTitle: string;
  /** 面包屑回跳到第 depth 层（0 基，指 entries 内下标）。 */
  onJumpTo: (depth: number) => void;
  /** 退出覆盖层（面包屑点「主会话」/ `Esc`）。 */
  onClose: () => void;
  /** 当前层历史拉取失败后的重试。 */
  onRetry: (threadId: string) => void;
  /** 子代理里再遇到协作工具卡时可继续下钻。 */
  onOpenChild: (threadId: string, title: string) => void;
  /** 主会话线程 id，透传给气泡层拦截「子→主」钻取按钮（目标是主会话时不渲染）。 */
  rootThreadId?: string | null;
}

export function ThreadOverlay({
  entries,
  rootTitle,
  onJumpTo,
  onClose,
  onRetry,
  onOpenChild,
  rootThreadId,
}: ThreadOverlayProps) {
  const top = entries[entries.length - 1];
  const streamRef = useRef<HTMLDivElement | null>(null);
  const stickRef = useRef(true);

  // Esc 退出（键盘快捷，头部不再放返回/关闭按钮）。
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // 换层/新内容时：仍贴底才跟随滚到底（与主会话一致，用户上翻不抢滚）。
  useEffect(() => {
    const el = streamRef.current;
    if (!el) return;
    if (!stickRef.current) return;
    const id = requestAnimationFrame(() => {
      const target = streamRef.current;
      if (target) target.scrollTop = target.scrollHeight;
    });
    return () => cancelAnimationFrame(id);
  }, [top?.threadId, top?.msgs.length]);

  // 换层即重置贴底标记（新层从头看更符合预期）。
  useEffect(() => {
    stickRef.current = true;
  }, [top?.threadId]);

  const rows = useMemo(() => top?.msgs ?? [], [top]);
  const topThreadId = top?.threadId ?? null;
  // 与主对话一致：按 user/cronRun 分轮，每轮只有最后一个 agent 显示 footer（时间/复制/TTS）。
  const lastAgentInRound = useMemo(() => {
    const lasts = new Set<ChatMsg>();
    let lastAgent: ChatMsg | undefined;
    for (const m of rows) {
      if ((m.role === "user" || m.cronRun) && lastAgent) {
        lasts.add(lastAgent);
        lastAgent = undefined;
      }
      if (m.role === "agent") lastAgent = m;
    }
    if (lastAgent) lasts.add(lastAgent);
    return lasts;
  }, [rows]);
  /** 子代理右侧定位：独立实例，钻取态显示栈顶子会话的用户提问目录（<2 条自动隐藏）。 */
  const {
    queries: queryQueries,
    activeKey: queryActiveKey,
    handleScroll: handleQueryScroll,
    scrollToQuery,
  } = useQueryIndexSync(rows, streamRef, topThreadId);

  if (!top) return null;

  return (
    <section className="thread-overlay" role="region" aria-label="子代理运行过程">
      <header className="thread-overlay__bar">
        {/* 面包屑即导航：首项=回主会话（退出覆盖层），前序层=回跳该层，末项=当前不可点。
            没有独立「返回」按钮，路径本身就是返回入口。 */}
        <nav className="thread-overlay__crumb" aria-label="钻取路径">
          <button
            type="button"
            className="thread-overlay__crumb-root"
            onClick={onClose}
            title="返回主会话"
            aria-label="返回主会话"
          >
            <span className="thread-overlay__crumb-arrow" aria-hidden="true">
              ‹
            </span>
            <span className="thread-overlay__crumb-label">{rootTitle || "主会话"}</span>
          </button>
          {entries.map((e, i) => {
            const isTop = i === entries.length - 1;
            return (
              <span key={e.threadId} className="thread-overlay__crumb-node">
                <span className="thread-overlay__crumb-sep" aria-hidden="true">
                  /
                </span>
                {isTop ? (
                  <span className="thread-overlay__crumb-item is-current" title={`${e.title} · ${e.threadId}`}>
                    {e.title}
                  </span>
                ) : (
                  <button
                    type="button"
                    className="thread-overlay__crumb-item thread-overlay__crumb-btn"
                    title={`返回 ${e.title}`}
                    onClick={() => onJumpTo(i)}
                  >
                    {e.title}
                  </button>
                )}
              </span>
            );
          })}
        </nav>

        {top.running && (
          <span className="thread-overlay__tag">
            <i className="thread-overlay__dot" aria-hidden="true" />
            运行中
          </span>
        )}
      </header>

      <div
        className="thread-overlay__stream"
        ref={streamRef}
        onScroll={(e) => {
          const el = e.currentTarget;
          stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
          handleQueryScroll();
        }}
      >
        <div className="thread-overlay__stream-inner">
          {top.status === "loading" && rows.length === 0 && (
            <div className="thread-overlay__hint">正在载入子代理记录…</div>
          )}
          {top.status === "error" && (
            <div className="thread-overlay__error">
              <span>载入失败：{top.error || "未知错误"}</span>
              <button type="button" className="thread-overlay__retry" onClick={() => onRetry(top.threadId)}>
                重试
              </button>
            </div>
          )}
          {top.status === "ok" && rows.length === 0 && (
            <div className="thread-overlay__hint">该子代理暂无记录。</div>
          )}
          {rows.map((m) => (
            <MsgBubble
              key={m.key}
              m={m}
              running={top.running}
              hideAll={m.role === "agent" && !lastAgentInRound.has(m)}
              onOpenChild={onOpenChild}
              rootThreadId={rootThreadId}
            />
          ))}
          {top.running && (
            <div className="thread-overlay__typing" role="status" aria-live="polite">
              <span className="thread-overlay__typing-dots" aria-hidden="true">
                <i />
                <i />
                <i />
              </span>
              <span>子代理运行中…</span>
            </div>
          )}
        </div>
      </div>
      {/* 子代理右侧定位：栈顶子会话的用户提问目录（≥2 条才显，与主会话实例独立）。 */}
      <QueryIndex queries={queryQueries} activeKey={queryActiveKey} onJump={scrollToQuery} />
    </section>
  );
}
