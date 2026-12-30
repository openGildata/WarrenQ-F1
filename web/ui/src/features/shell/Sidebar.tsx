// Home 侧栏（对标 release home-sidebar.ts + home-conversation-list.ts 去 lit 化 React 重写）。
// 类名/DOM 与源一致以复用样式：home-sidebar / agent / divider / body / menu / conv。
// 新建工作区走 HomeCreateWorkspaceDialog 弹窗（对标源 home-create-agent 弹窗语义）。
// 数据走 小Q（workspaces + thread/list），后端 gateway 废弃不用（见 06-frontend-migration.md）。
// 菜单 4 项：新建任务/技能广场/专家智库/定时任务；
// cron 为占位视图（App 侧空态），与源一致。
// 个人中心入口已上移到公共头部 `features/shell/AppHeader.tsx`（用户 icon），本侧栏不再承载。
import "./home-sidebar.css";
import { useEffect, useMemo, useState } from "react";
import { listWorkspaces } from "../../api/workspaces";
import { fetchAllThreads, fetchThreads } from "../../api/xiaoq";
import { buildChannelMap, buildChannelPlatformMap, listChannelBindings } from "../../api/channels";
import { fetchCronThreadIds } from "../../entities/cron/api";
import { getWsClient } from "../../api/ws-client";
import { useLocation } from "react-router";
import { navigate } from "../../app/routing";
import { currentWorkspace, useWebStore } from "../../app/store";
import { XIAOQ_WS_URL, conversationRuntimeStatus, field, type RightView, type ThreadItem } from "../../api/types";
import { DropdownSelect } from "../../shared/ui-kit/DropdownSelect";
import { Tooltip } from "../../shared/ui-kit/Tooltip";
import { HomeConversationList } from "./HomeConversationList";
import { HomeCreateWorkspaceDialog } from "./HomeCreateWorkspaceDialog";
import { useConversationStatuses } from "./useConversationStatuses";
import {
  HOME_COLLAPSE_MARKUP,
  homeMenuIcon,
  type HomeMenuIconKey,
} from "./homeIcons";

type MenuKey = "newTask" | "skills" | "expertCenter" | "cron";

interface MenuItem {
  key: MenuKey;
  label: string;
  iconKey: HomeMenuIconKey;
  /** home 壳内子页；外跳项为 null（走 externalUrl）。 */
  view: RightView | null;
  externalUrl?: string;
}

const MENU_ITEMS: readonly MenuItem[] = [
  { key: "newTask", label: "新建任务", iconKey: "newTask", view: "home" },
  { key: "skills", label: "技能广场", iconKey: "skills", view: "skills" },
  { key: "expertCenter", label: "专家智库", iconKey: "expertCenter", view: "expert" },
  { key: "cron", label: "定时任务", iconKey: "cron", view: "cron" },
];

export const MENU_COLLAPSED_KEY = "xiaoq.home.menu-collapsed.v1";

export function readMenuCollapsed(): boolean {
  try {
    return localStorage.getItem(MENU_COLLAPSED_KEY) === "1";
  } catch {
    return false;
  }
}

function threadListSignature(threads: ThreadItem[]): string {
  // recency_at drives list time/order; updated_at stays for status/unread probes.
  // A resume bumps only updated_at, which no longer retimes or reorders rows.
  return JSON.stringify(threads.map((thread) => [
    thread.id, thread.updated_at, thread.recency_at, thread.name, thread.runtimeStatus, thread.readState?.revision,
  ]));
}

export function Sidebar({
  menuCollapsed,
  onToggleMenuCollapse,
}: {
  menuCollapsed: boolean;
  onToggleMenuCollapse: () => void;
}) {
  const {
    workspaces,
    currentWorkspaceId,
    threads,
    threadsLive,
    activeThreadId,
    setWorkspaces,
    setCurrentWorkspaceId,
    setThreads,
    setActiveThreadId,
    mergeThreads,
    setLoadingThreads,
    loadingThreads,
  } = useWebStore();
  // 高亮以 router pathname 为准（store.view 仅同步展示用）。
  const location = useLocation();
  const [createOpen, setCreateOpen] = useState(false);
  const [search, setSearch] = useState("");
  const [err, setErr] = useState<string | null>(null);
  // 渠道对话：threadId -> chatId（来自 GET /api/channels/bindings），state 引用稳定。
  const [channelMap, setChannelMap] = useState<Record<string, string>>({});
  /** 渠道对话：threadId -> platform（老数据缺失为 null，前端兜底显示 `小Q`）。 */
  const [channelPlatformMap, setChannelPlatformMap] = useState<Record<string, string | null>>({});
  // 渠道 Tab 用全量 thread 按绑定求交（不过滤 cwd，跨工作区可见）。
  const [channelThreads, setChannelThreads] = useState<ThreadItem[]>([]);
  // 定时任务跑过的 threadId（`GET /api/cron/threads`），用于标题后打「定时」徽标。
  const [cronThreadIds, setCronThreadIds] = useState<Set<string>>(() => new Set());
  const [statusRefresh, setStatusRefresh] = useState(0);
  const ws = currentWorkspace(workspaces, currentWorkspaceId);

  async function refreshThreads(cwd: string) {
    setLoadingThreads(true);
    try {
      const { items, live } = await fetchThreads(cwd);
      const filtered = items.filter((t) => !t.cwd || t.cwd === cwd);
      mergeThreads(filtered, live);
      if (live) setStatusRefresh((version) => version + 1);
    } finally {
      setLoadingThreads(false);
    }
  }

  async function refreshChannelThreads() {
    try {
      const bindings = await listChannelBindings();
      const map = buildChannelMap(bindings);
      setChannelMap(map);
      setChannelPlatformMap(buildChannelPlatformMap(bindings));
      const ids = new Set(Object.keys(map));
      if (ids.size === 0) {
        setChannelThreads([]);
        return;
      }
      const all = await fetchAllThreads(100);
      setChannelThreads(all.filter((t) => ids.has(t.id)));
    } catch {
      // 渠道列表失败不挡正常对话。
    }
  }

  useEffect(() => {
    const target = workspaces.find((w) => w.id === currentWorkspaceId);
    if (target) void refreshThreads(target.cwd);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [currentWorkspaceId]);

  // 实时刷新（免 F5）：定时任务 / 渠道由 web/server 各自起一条 WS 连接调 `thread/start`
  //（`cron/executor.rs`、`channels/mod.rs`），上游把 `thread/started` 广播给所有已握手连接，
  // 浏览器 `/rpc` 这条也收得到 → 这里收到就重拉列表。
  // 另加 20s 兜底轮询（页面隐藏时跳过）+ 页面重新可见立即刷一次：覆盖浏览器 WS 断连期间
  // 漏掉的线程（headless 建成时前端不在线，重连后不会补发广播）。
  useEffect(() => {
    let timer: number | null = null;
    let disposed = false;
    let last = 0;
    // 内容签名：轮询到同样的列表就不 setState，避免无谓重渲染。
    let lastSig = "";

    /** 与 refreshThreads/refreshChannelThreads 同语义，但读 `getState()` 取最新工作区，避免闭包陈旧。 */
    async function refreshAll(): Promise<void> {
      if (disposed) return;
      const state = useWebStore.getState();
      const cwd = state.workspaces.find((w) => w.id === state.currentWorkspaceId)?.cwd;
      if (cwd) {
        try {
          const { items, live } = await fetchThreads(cwd);
          const next = items.filter((t) => !t.cwd || t.cwd === cwd);
          if (disposed) return;
          const current = useWebStore.getState();
          if (current.currentWorkspaceId === state.currentWorkspaceId) {
            const sig = `${cwd}:${threadListSignature(next)}`;
            if (sig !== lastSig) {
              lastSig = sig;
              current.mergeThreads(next, live);
            }
            if (live) setStatusRefresh((version) => version + 1);
          }
        } catch {
          // 轮询失败静默：不打扰正在用的界面。
        }
      }
      try {
        const bindings = await listChannelBindings();
        const map = buildChannelMap(bindings);
        const platformMap = buildChannelPlatformMap(bindings);
        const ids = new Set(Object.keys(map));
        if (disposed) return;
        // 同值 bail（函数式 set），避免每轮生成新对象触发渲染。
        setChannelMap((prev) => {
          const a = Object.keys(prev);
          const b = Object.keys(map);
          if (a.length === b.length && b.every((k) => prev[k] === map[k])) return prev;
          return map;
        });
        setChannelPlatformMap((prev) => {
          const a = Object.keys(prev);
          const b = Object.keys(platformMap);
          if (a.length === b.length && b.every((k) => prev[k] === platformMap[k])) return prev;
          return platformMap;
        });
        if (ids.size === 0) {
          // 无绑定：清空渠道行，但**不能 return**（后面还有定时标记要刷新）。
          setChannelThreads((prev) => (prev.length === 0 ? prev : []));
        } else {
          const all = await fetchAllThreads(100);
          const nextChannel = all.filter((t) => ids.has(t.id));
          if (disposed) return;
          setChannelThreads((prev) =>
            threadListSignature(prev) === threadListSignature(nextChannel) ? prev : nextChannel,
          );
          if (!cwd && all.length > 0) setStatusRefresh((version) => version + 1);
        }
      } catch {
        // 渠道列表失败不挡正常对话。
      }
      try {
        const ids = await fetchCronThreadIds();
        if (disposed) return;
        setCronThreadIds((prev) => {
          if (prev.size === ids.size && [...ids].every((id) => prev.has(id))) return prev;
          return ids;
        });
      } catch {
        // 定时标记失败不影响列表。
      }
    }

    /** 去抖 + 最小间隔 2s：一轮 turn 会连发多条通知，别把列表打爆。 */
    function schedule(): void {
      if (disposed || timer != null) return;
      const wait = Math.max(400, 2000 - (Date.now() - last));
      timer = window.setTimeout(() => {
        timer = null;
        last = Date.now();
        void refreshAll();
      }, wait);
    }

    // 首屏补一次（挂载时的 refreshThreads 只拉了工作区那一段，渠道/定时标记还要另外两份）。
    void refreshAll();

    const offNotification = getWsClient(XIAOQ_WS_URL).onNotification((n) => {
      // 新建（定时/渠道在服务端建的线程）/删除/归档/改名/跑完都会影响列表。
      const runtime = n.method === "thread/status/changed"
        ? conversationRuntimeStatus(field(n.params, "status"))
        : undefined;
      if (
        n.method === "thread/started" ||
        n.method === "thread/deleted" ||
        n.method === "thread/archived" ||
        n.method === "thread/unarchived" ||
        n.method === "thread/name/updated" ||
        n.method === "turn/completed" ||
        runtime === "idle" ||
        runtime === "notLoaded"
      ) {
        schedule();
      }
    });

    const poll = window.setInterval(() => {
      if (document.hidden) return;
      void refreshAll();
    }, 20_000);

    const onVisible = () => {
      if (!document.hidden) void refreshAll();
    };
    document.addEventListener("visibilitychange", onVisible);

    return () => {
      disposed = true;
      offNotification();
      window.clearInterval(poll);
      if (timer != null) window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
    // 空依赖：内部一律走 getState()/函数式 set，不捕获会变的 props/state。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function refreshWorkspaces(selectId?: string) {
    try {
      const list = await listWorkspaces();
      setWorkspaces(list);
      if (selectId) setCurrentWorkspaceId(selectId);
      else if (!currentWorkspaceId && list.length > 0) setCurrentWorkspaceId(list[0].id);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    }
  }

  const wsThreads = useMemo(() => {
    const list = threads.filter((t) => !ws || !t.cwd || t.cwd === ws.cwd);
    return list;
  }, [threads, ws]);
  const { threadStatuses, unreadThreadIds } = useConversationStatuses(wsThreads, channelThreads, cronThreadIds, statusRefresh);

  // 工作区下拉项：稳定引用，避免每次渲染生成新数组（DropdownSelect 依赖内容签名，但少一次算一次）。
  const workspaceItems = useMemo(
    () =>
      workspaces.map((w) => ({
        id: w.id,
        label: w.name,
        meta: w.cwd,
        icon: { kind: "initial" as const, value: w.name },
      })),
    [workspaces],
  );

  function isActive(item: MenuItem): boolean {
    if (item.externalUrl) return false;
    const path = location.pathname.replace(/\/+$/, "") || "/";
    if (item.key === "newTask") return path === "/home";
    if (item.view) return path === `/home/${item.view}`;
    return false;
  }

  function handleItemClick(item: MenuItem) {
    setErr(null);
    if (item.externalUrl) {
      window.open(item.externalUrl, "_blank", "noopener,noreferrer");
      return;
    }
    if (item.key === "newTask") {
      setActiveThreadId(null);
      navigate("home");
      return;
    }
    if (item.view) {
      navigate(item.view);
      return;
    }
  }

  function menuIcon(key: HomeMenuIconKey, active: boolean) {
    return homeMenuIcon(key, active);
  }

  return (
    <aside className="home-sidebar" aria-label="工作台侧栏">
      <header className="home-sidebar__agent">
        <div className="home-sidebar__agent-select">
          <DropdownSelect
            variant="agent-select"
            fullWidth
            placeholder="选择工作区"
            value={currentWorkspaceId ?? undefined}
            items={workspaceItems}
            searchable={false}
            onChange={(d) => {
              setThreads([], false);
              setActiveThreadId(null);
              setCurrentWorkspaceId(d.value || null);
            }}
            footerLabel="新建工作区"
            onFooterClick={() => setCreateOpen(true)}
          />
        </div>
      </header>
      <HomeCreateWorkspaceDialog
        open={createOpen}
        onClose={() => setCreateOpen(false)}
        onCreated={(created) => {
          setCreateOpen(false);
          setThreads([], false);
          setActiveThreadId(null);
          void refreshWorkspaces(created.id);
        }}
      />
      <div className="home-sidebar__divider" aria-hidden="true" />

      <div className="home-sidebar__body">
        {menuCollapsed ? (
          <nav className="home-menu home-menu--icons" aria-label="扩展功能">
            <div className="home-menu__icons-row">
              {MENU_ITEMS.map((item) => {
                const active = isActive(item);
                return (
                  <Tooltip key={item.key} content={item.label} dark placement="top" offset={8}>
                    <button
                      type="button"
                      className={`home-menu__icon-btn${active ? " home-menu__icon-btn--active" : ""}`}
                      aria-label={item.label}
                      aria-current={active ? "page" : "false"}
                      onClick={() => handleItemClick(item)}
                    >
                      <span
                        className="home-menu__icon"
                        aria-hidden="true"
                        dangerouslySetInnerHTML={{ __html: menuIcon(item.iconKey, active) }}
                      />
                    </button>
                  </Tooltip>
                );
              })}
            </div>
            <Tooltip content="展开目录" dark placement="top" offset={8}>
              <button
                type="button"
                className="home-sidebar__collapse"
                aria-label="展开目录"
                onClick={onToggleMenuCollapse}
                dangerouslySetInnerHTML={{ __html: HOME_COLLAPSE_MARKUP }}
              />
            </Tooltip>
          </nav>
        ) : (
          <nav className="home-menu" aria-label="扩展功能">
            <div className="home-menu__row">
              {(() => {
                const newTask = MENU_ITEMS[0];
                const active = isActive(newTask);
                return (
                  <button
                    type="button"
                    className={`home-menu__item${active ? " home-menu__item--active" : ""}`}
                    aria-current={active ? "page" : "false"}
                    onClick={() => handleItemClick(newTask)}
                  >
                    <span
                      className="home-menu__icon"
                      aria-hidden="true"
                      dangerouslySetInnerHTML={{ __html: menuIcon(newTask.iconKey, active) }}
                    />
                    <span className="home-menu__text">{newTask.label}</span>
                  </button>
                );
              })()}
              <Tooltip content="收起目录" dark placement="top" offset={8}>
                <button
                  type="button"
                  className="home-sidebar__collapse"
                  aria-label="收起目录"
                  onClick={onToggleMenuCollapse}
                  dangerouslySetInnerHTML={{ __html: HOME_COLLAPSE_MARKUP }}
                />
              </Tooltip>
            </div>
            {MENU_ITEMS.slice(1).map((item) => {
              const active = isActive(item);
              return (
                <button
                  key={item.key}
                  type="button"
                  className={`home-menu__item${active ? " home-menu__item--active" : ""}`}
                  aria-current={active ? "page" : "false"}
                  onClick={() => handleItemClick(item)}
                >
                  <span
                    className="home-menu__icon"
                    aria-hidden="true"
                    dangerouslySetInnerHTML={{ __html: menuIcon(item.iconKey, active) }}
                  />
                  <span className="home-menu__text">{item.label}</span>
                </button>
              );
            })}
          </nav>
        )}

        <HomeConversationList
          threads={wsThreads}
          channelThreads={channelThreads}
          threadStatuses={threadStatuses}
          unreadThreadIds={unreadThreadIds}
          channelMap={channelMap}
          channelPlatformMap={channelPlatformMap}
          cronThreadIds={cronThreadIds}
          searchQuery={search}
          onSearch={setSearch}
          activeThreadId={activeThreadId}
          onSelect={(id) => {
            setActiveThreadId(id);
            navigate("chat");
          }}
          onChanged={() => {
            if (ws) void refreshThreads(ws.cwd);
            void refreshChannelThreads();
          }}
        />
        {loadingThreads && <div className="muted">加载中…</div>}
        {!threadsLive && wsThreads.length > 0 && <span className="badge">mock</span>}
      </div>
      {err && <div className="error">{err}</div>}
    </aside>
  );
}
