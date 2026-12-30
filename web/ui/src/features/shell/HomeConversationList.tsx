// 左侧任务列表（对标 release home-conversation-list.ts 去 lit 化 React 重写）。
// 类名/DOM 与源一致以复用样式：home-conv / header / search / list / item / title-row / time / more。
// 数据走 小Q thread（ThreadItem），排序/搜索/高亮语义与源 session-search 一致的简化版：
// 置顶优先 + recency_at（最后一次任务开始/完成时间）降序，打开对话不刷新时间、不重排；
// query trim 后大小写不敏感包含，命中片段包 highlight span。
// 行操作：置顶（localStorage）/重命名（thread/name/set）/删除（thread/delete + 确认），
// 由 more-expand 语义的 hover "..." 触发器 + 固定面板实现（源行为：hover 才显示）。

import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { threadRecencyAt, type ConversationStatus, type ThreadItem } from "../../api/types";
import { renameThread, deleteThread } from "../../api/xiaoq";
import { channelDisplayName } from "../../api/channels";
import { stripComposerTags } from "../../shared/lib/composerTags";
import { showConfirmModal } from "../../shared/ui-kit/Modal";
import {
  HOME_CLEAR_MARKUP,
  HOME_DELETE_MARKUP,
  HOME_EDIT_MARKUP,
  HOME_MORE_MARKUP,
  HOME_PIN_MARKUP,
  HOME_SEARCH_MARKUP,
  HOME_THREAD_STATUS_ICONS,
  HOME_UNPIN_MARKUP,
  EMPTY_SEARCH_SRC,
  EMPTY_TASKS_SRC,
} from "./homeIcons";

const PIN_KEY = "xiaoq.home.pinnedThreads.v1";

function readPins(): Set<string> {
  try {
    const raw = localStorage.getItem(PIN_KEY);
    if (!raw) return new Set();
    const arr = JSON.parse(raw) as unknown;
    return new Set(Array.isArray(arr) ? arr.filter((x) => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}

function writePins(pins: Set<string>) {
  try {
    localStorage.setItem(PIN_KEY, JSON.stringify([...pins]));
  } catch {
    // ignore
  }
}

export function formatHomeTime(ts: number | null | undefined): string {
  if (!ts) return "暂无更新时间";
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function highlightTitle(title: string, query: string) {
  const q = query.trim();
  if (!q) return title;
  const idx = title.toLowerCase().indexOf(q.toLowerCase());
  if (idx < 0) return title;
  return (
    <>
      {title.slice(0, idx)}
      <span className="home-conv__item-title-highlight">{title.slice(idx, idx + q.length)}</span>
      {title.slice(idx + q.length)}
    </>
  );
}

interface RowAction {
  id: "pin-toggle" | "rename" | "delete";
  label: string;
  markup: string;
}

export type ConvTab = "normal" | "channel";

const CONV_TAB_KEY = "xiaoq.home.convTab.v1";

function readConvTab(): ConvTab {
  try {
    const raw = localStorage.getItem(CONV_TAB_KEY);
    return raw === "channel" ? "channel" : "normal";
  } catch {
    return "normal";
  }
}

export function HomeConversationList({
  threads,
  channelThreads,
  channelMap,
  channelPlatformMap,
  cronThreadIds,
  threadStatuses,
  unreadThreadIds,
  searchQuery,
  onSearch,
  activeThreadId,
  onSelect,
  onChanged,
}: {
  threads: ThreadItem[];
  /** 全量 thread 按绑定求交（Sidebar 提供，不过滤 cwd）。 */
  channelThreads: ThreadItem[];
  /** threadId -> chatId（来自 /api/channels/bindings）。 */
  channelMap: Record<string, string>;
  /** threadId -> platform（老数据缺失为 null，兜底显示 `小Q`）。 */
  channelPlatformMap: Record<string, string | null>;
  /** 定时任务跑过的 threadId（`GET /api/cron/threads`），标题后打「定时」徽标。 */
  cronThreadIds: Set<string>;
  threadStatuses: ReadonlyMap<string, ConversationStatus>;
  unreadThreadIds: ReadonlySet<string>;
  searchQuery: string;
  onSearch: (q: string) => void;
  activeThreadId: string | null;
  onSelect: (id: string) => void;
  onChanged: () => void;
}) {
  const [pins, setPins] = useState<Set<string>>(() => readPins());
  const [tab, setTab] = useState<ConvTab>(() => readConvTab());
  const [openMenuFor, setOpenMenuFor] = useState<string | null>(null);
  const [menuPos, setMenuPos] = useState<{ left: number; top: number } | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const triggerRefs = useRef<Map<string, HTMLButtonElement>>(new Map());

  const query = searchQuery.trim();

  // 绑定 id 集合：channelMap 为 Sidebar state，引用稳定，可直接进 useMemo 依赖。
  const channelIds = useMemo(() => new Set(Object.keys(channelMap ?? {})), [channelMap]);

  // 正常 Tab 剔除渠道 thread（同 id 若两边都有，只归渠道）。
  const normalSource = useMemo(
    () => threads.filter((t) => !channelIds.has(t.id)),
    [threads, channelIds],
  );

  // 渠道 Tab 取两边并集（channelThreads 为主 + 当前工作区内已含的绑定），按 id 去重。
  const channelSource = useMemo(() => {
    const byId = new Map<string, ThreadItem>();
    for (const t of channelThreads) byId.set(t.id, t);
    for (const t of threads) {
      if (channelIds.has(t.id) && !byId.has(t.id)) byId.set(t.id, t);
    }
    return [...byId.values()];
  }, [channelThreads, threads, channelIds]);

  const channelIdsKey = useMemo(() => [...channelIds].sort().join(","), [channelIds]);
  // 平台签名：platform 回填（同 id 从无到有）也要刷新标题；Sidebar 侧已同值 bail，引用稳定可进依赖。
  const channelPlatformKey = useMemo(
    () =>
      [...channelIds]
        .sort()
        .map((id) => `${id}:${channelPlatformMap?.[id] ?? ""}`)
        .join("|"),
    [channelIds, channelPlatformMap],
  );
  // 定时集合的内容签名（Set 引用每轮可能新建，进依赖需转成稳定字符串）。
  const cronIdsKey = useMemo(() => [...cronThreadIds].sort().join(","), [cronThreadIds]);

  const rows = useMemo(() => {
    const q = query.toLowerCase();
    const base = tab === "channel" ? channelSource : normalSource;
    const list = base.map((t) => {
      // 渠道 Tab：已命名（初始化 xx小Q/用户改名/AI 标题）用纯名，无名兜底按平台显示 xx小Q（无归属只显示 `小Q`）；
      // 正常 Tab 保持 `name || preview`。
      const rawName = (t.name ?? "").trim();
      const title =
        tab === "channel"
          ? rawName
            ? stripComposerTags(rawName)
            : channelDisplayName(channelPlatformMap?.[t.id])
          : stripComposerTags(t.name || t.preview);
      return {
        ...t,
        title,
      pinned: pins.has(t.id),
      // 定时任务建的对话：优先用 `threadSource === "cron"`（协议字段，当前上游列表不透出），
      // 兜底用 `/api/cron/threads` 的运行日志 sessionId 集合。
      isCron: t.threadSource === "cron" || cronThreadIds.has(t.id),
      };
    });
    const filtered = q
      ? list.filter((t) => {
          const titleLower = t.title.toLowerCase();
          if (titleLower.includes(q)) return true;
          // 标题已去 `@`，兼容用户按旧习惯搜 `@xxx`。
          const nq = q.replace(/@/g, "");
          return nq !== q && nq !== "" ? titleLower.includes(nq) : false;
        })
      : list;
    filtered.sort((a, b) => {
      if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
      return threadRecencyAt(b) - threadRecencyAt(a);
    });
    return filtered;
    // channelIds / cronThreadIds 为 Set（引用天然易变），用内容签名避免无谓重算。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, normalSource, channelSource, query, pins, channelIdsKey, channelPlatformKey, cronIdsKey]);

  useEffect(() => {
    if (!openMenuFor) return;
    const close = (e: PointerEvent) => {
      const el = e.target as Node | null;
      if (menuRef.current?.contains(el as Node)) return;
      if (triggerRefs.current.get(openMenuFor)?.contains(el as Node)) return;
      setOpenMenuFor(null);
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpenMenuFor(null);
    };
    document.addEventListener("pointerdown", close, true);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("pointerdown", close, true);
      document.removeEventListener("keydown", esc);
    };
  }, [openMenuFor]);

  function togglePin(id: string) {
    setPins((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      writePins(next);
      return next;
    });
    setOpenMenuFor(null);
  }

  function openRename(id: string, current: string) {
    setOpenMenuFor(null);
    showConfirmModal({
      mode: "rename",
      title: "重命名对话",
      confirmText: "确定",
      cancelText: "取消",
      inputValue: current,
      inputPlaceholder: "请输入对话名称",
      showCloseButton: true,
      showCancelButton: true,
      closeOnConfirm: false,
      onConfirm: async (value) => {
        const v = (value ?? "").trim();
        if (!v) return false;
        try {
          await renameThread(id, v);
          onChanged();
          return true;
        } catch {
          return false;
        }
      },
    });
  }

  function openDelete(id: string, title: string) {
    setOpenMenuFor(null);
    showConfirmModal({
      mode: "confirm",
      title: `删除对话 ${title}？`,
      message: "删除后不可恢复",
      confirmText: "删除",
      cancelText: "取消",
      onConfirm: async () => {
        try {
          await deleteThread(id);
          onChanged();
          return true;
        } catch {
          return false;
        }
      },
    });
  }

  function openMenu(id: string) {
    const btn = triggerRefs.current.get(id);
    if (btn) {
      const r = btn.getBoundingClientRect();
      setMenuPos({ left: Math.min(r.left, window.innerWidth - 140), top: r.bottom + 4 });
    } else {
      setMenuPos(null);
    }
    setOpenMenuFor((cur) => (cur === id ? null : id));
  }

  function switchTab(next: ConvTab) {
    setTab(next);
    try {
      localStorage.setItem(CONV_TAB_KEY, next);
    } catch {
      // ignore
    }
  }

  return (
    <div className="home-conv">
      <div className="home-conv__header">
        <span className="home-conv__title">任务列表</span>
        <div className="home-conv__tabs" role="tablist" aria-label="对话来源">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "normal"}
            className={`home-conv__tab${tab === "normal" ? " home-conv__tab--active" : ""}`}
            onClick={() => switchTab("normal")}
          >
            正常对话
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "channel"}
            className={`home-conv__tab${tab === "channel" ? " home-conv__tab--active" : ""}`}
            onClick={() => switchTab("channel")}
          >
            渠道对话
          </button>
        </div>
      </div>
      <div className="home-conv__search">
        <span
          className="home-conv__search-icon"
          aria-hidden="true"
          dangerouslySetInnerHTML={{ __html: HOME_SEARCH_MARKUP }}
        />
        <input
          className="home-conv__search-input"
          type="text"
          placeholder="搜索任务名称"
          value={searchQuery}
          onChange={(e) => onSearch(e.target.value)}
        />
        {searchQuery.length > 0 && (
          <button
            type="button"
            className="home-conv__search-clear"
            aria-label="清空搜索"
            title="清空搜索"
            onClick={() => onSearch("")}
            dangerouslySetInnerHTML={{ __html: HOME_CLEAR_MARKUP }}
          />
        )}
      </div>
      <div className="home-conv__list" role="listbox" aria-label="任务列表">
        {rows.length === 0 ? (
          query ? (
            <div className="home-conv__empty-state home-conv__empty-state--search">
              <span className="home-conv__empty-state-icon" aria-hidden="true">
                <img src={EMPTY_SEARCH_SRC} alt="" width={72} height={72} loading="lazy" decoding="async" />
              </span>
              <div className="home-conv__empty-state-text">
                <span className="home-conv__empty-state-title">暂无数据</span>
                <span className="home-conv__empty-state-desc">请更换关键词或筛选条件</span>
              </div>
            </div>
          ) : (
            <div className="home-conv__empty-state">
              <span className="home-conv__empty-state-icon" aria-hidden="true">
                <img src={EMPTY_TASKS_SRC} alt="" width={72} height={72} loading="lazy" decoding="async" />
              </span>
              <div className="home-conv__empty-state-text">
                {tab === "channel" ? (
                  <>
                    <span className="home-conv__empty-state-title">暂无渠道对话</span>
                    <span className="home-conv__empty-state-desc">绑定渠道后从 IM 发起的对话会出现在这里</span>
                  </>
                ) : (
                  <>
                    <span className="home-conv__empty-state-title">暂无任务</span>
                    <span className="home-conv__empty-state-desc">点击上方「新建」开始任务</span>
                  </>
                )}
              </div>
            </div>
          )
        ) : (
          rows.map((t) => {
            const active = t.id === activeThreadId;
            const status = threadStatuses.get(t.id);
            const unread = status === "succeeded" && unreadThreadIds.has(t.id);
            const statusIcon = status === "running" || status === "pending" || status === "failed"
              ? HOME_THREAD_STATUS_ICONS[status]
              : undefined;
            const actions: RowAction[] = [
              { id: "pin-toggle", label: t.pinned ? "取消置顶" : "置顶", markup: t.pinned ? HOME_UNPIN_MARKUP : HOME_PIN_MARKUP },
              { id: "rename", label: "重命名", markup: HOME_EDIT_MARKUP },
              { id: "delete", label: "删除", markup: HOME_DELETE_MARKUP },
            ];
            return (
              <div
                key={t.id}
                className={`home-conv__item${active ? " home-conv__item--active" : ""}`}
                role="option"
                aria-selected={active}
                aria-description={unread ? "成功，未读" : statusIcon?.label}
                tabIndex={0}
                onClick={() => onSelect(t.id)}
                onKeyDown={(e) => {
                  // 只处理行本身的键盘激活；行内「更多」按钮的 Enter/Space 自行处理。
                  if (e.target !== e.currentTarget) return;
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    onSelect(t.id);
                  }
                }}
              >
                <span className="home-conv__item-title-row">
                  <span className="home-conv__item-title" title={t.title}>
                    {highlightTitle(t.title, query)}
                  </span>
                  {unread && (
                    <span className="home-conv__item-unread-dot" title="未读" aria-hidden="true" />
                  )}
                  {statusIcon && (
                    <span className="home-conv__item-icons" aria-hidden="true">
                      <span
                        className={`home-conv__item-icon${status === "running" ? " home-conv__item-icon--loading" : ""}`}
                        title={statusIcon.label}
                        dangerouslySetInnerHTML={{ __html: statusIcon.markup }}
                      />
                    </span>
                  )}
                  {t.isCron ? (
                    <span className="home-conv__item-badge" title="定时任务创建的对话">
                      定时
                    </span>
                  ) : null}
                  <span
                    className="home-conv__item-more"
                    onClick={(e) => e.stopPropagation()}
                    onPointerDown={(e) => e.stopPropagation()}
                  >
                    <span className="more-expand">
                      <button
                        ref={(el) => {
                          if (el) triggerRefs.current.set(t.id, el);
                          else triggerRefs.current.delete(t.id);
                        }}
                        type="button"
                        className={`more-expand__trigger${openMenuFor === t.id ? " open" : ""}`}
                        aria-label="更多操作"
                        onClick={(e) => {
                          e.stopPropagation();
                          openMenu(t.id);
                        }}
                        dangerouslySetInnerHTML={{ __html: HOME_MORE_MARKUP }}
                      />
                    </span>
                    {openMenuFor === t.id &&
                      menuPos &&
                      createPortal(
                        <div
                          ref={menuRef}
                          className="more-expand__panel"
                          style={{ left: menuPos.left, top: menuPos.top }}
                          onClick={(e) => e.stopPropagation()}
                        >
                          {actions.map((a) => (
                            <button
                              key={a.id}
                              type="button"
                              className="more-expand__item"
                              onClick={() => {
                                if (a.id === "pin-toggle") togglePin(t.id);
                                else if (a.id === "rename") openRename(t.id, t.title);
                                else openDelete(t.id, t.title);
                              }}
                            >
                              <span
                                className="more-expand__item-icon"
                                dangerouslySetInnerHTML={{ __html: a.markup }}
                              />
                              <span className="more-expand__item-label">{a.label}</span>
                            </button>
                          ))}
                        </div>,
                        document.body,
                      )}
                  </span>
                </span>
                {tab === "channel" && channelMap[t.id] ? (
                  <span className="home-conv__item-sub" title={channelMap[t.id]}>
                    {channelMap[t.id]}
                  </span>
                ) : null}
                <span className="home-conv__item-time">{formatHomeTime(threadRecencyAt(t))}</span>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
