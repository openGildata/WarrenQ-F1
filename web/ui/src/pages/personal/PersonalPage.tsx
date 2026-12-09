// 个人中心绑定页（React 重写，对标源 integration-assistant.ts 容器语义）。
// 渲染七张渠道卡片（按 order）→ GET status+bindings+五平台账号聚合 → 10s 轮询。
// 微信走扫码直连弹窗，飞书/企微/钉钉走配置弹窗（校验落盘+WS/Stream 常驻），邮箱走 SMTP+验证码弹窗；
// 其余渠道走调试弹窗，已连接判定需 bindings 非空，无绑定只显示配置。
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  deleteDingtalkAccount,
  deleteEmailBinding,
  deleteFeishuAccount,
  deleteWecomAccount,
  deleteWeixinAccount,
  fetchChannelBindings,
  fetchChannelStatus,
  fetchDingtalkAccounts,
  fetchEmailBinding,
  fetchFeishuAccounts,
  fetchWecomAccounts,
  fetchWeixinAccounts,
  postChannelWebhook,
  updateChannelBindingCwd,
} from "../../entities/channel/api";
import { listChannelConfigs } from "../../entities/channel/types";
import type {
  ChannelBinding,
  ChannelCardConfig,
  ChannelStatusSnapshot,
  DingtalkAccount,
  FeishuAccount,
  WecomAccount,
  WeixinAccount,
} from "../../entities/channel/types";
import { ChannelBindDialog } from "../../features/channel-bind/ChannelBindDialog";
import { listWorkspaces } from "../../api/workspaces";
import type { Workspace } from "../../api/types";
import { DingtalkBindDialog } from "../../features/channel-bind/DingtalkBindDialog";
import { EmailBindDialog } from "../../features/channel-bind/EmailBindDialog";
import { FeishuBindDialog } from "../../features/channel-bind/FeishuBindDialog";
import { WecomBindDialog } from "../../features/channel-bind/WecomBindDialog";
import { WeixinBindDialog } from "../../features/channel-bind/WeixinBindDialog";
import { ChannelCard } from "../../features/channel-bind/ChannelCard";
import { DropdownSelect } from "../../shared/ui-kit/DropdownSelect";
import type { DropdownSelectItem } from "../../shared/ui-kit/DropdownSelect";
import "./personal.css";

const POLL_MS = 10_000;

function isWeixin(id: string): boolean {
  return id === "weixin" || id === "wechat";
}

export function PersonalPage() {
  const [status, setStatus] = useState<ChannelStatusSnapshot | null>(null);
  const [bindings, setBindings] = useState<ChannelBinding[]>([]);
  const [weixinAccounts, setWeixinAccounts] = useState<WeixinAccount[]>([]);
  const [feishuAccounts, setFeishuAccounts] = useState<FeishuAccount[]>([]);
  const [wecomAccounts, setWecomAccounts] = useState<WecomAccount[]>([]);
  const [dingtalkAccounts, setDingtalkAccounts] = useState<DingtalkAccount[]>([]);
  const [emailBound, setEmailBound] = useState(false);
  const [dialogChannel, setDialogChannel] = useState<ChannelCardConfig | null>(null);
  const [showWeixin, setShowWeixin] = useState(false);
  const [showFeishu, setShowFeishu] = useState(false);
  const [showWecom, setShowWecom] = useState(false);
  const [showDingtalk, setShowDingtalk] = useState(false);
  const [showEmail, setShowEmail] = useState(false);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [savingCwd, setSavingCwd] = useState<string | null>(null);
  const [toast, setToast] = useState<{ message: string; error?: boolean } | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  // 工作区下拉选项：只保留已登记工作区（id=绝对路径cwd，与绑定b.cwd同口径），不要默认工作区选项。
  const workspaceSelectItems = useMemo<DropdownSelectItem[]>(
    () =>
      workspaces.map((w) => ({
        id: w.cwd,
        label: w.name,
        description: w.cwd,
        icon: { kind: "initial" as const, value: w.name },
      })),
    [workspaces],
  );

  function handleWsChange(chatId: string, next: string) {
    if (!next) return;
    setSavingCwd(chatId);
    void updateChannelBindingCwd(chatId, next)
      .then(() => {
        setToast({ message: `已设置 ${chatId} 工作区，重启后生效` });
        void refresh();
      })
      .catch((err) => {
        setToast({ message: err instanceof Error ? err.message : String(err), error: true });
      })
      .finally(() => setSavingCwd(null));
  }

  const refresh = useCallback(async () => {
    try {
      const [s, b, w, f, c, d, e] = await Promise.all([
        fetchChannelStatus(),
        fetchChannelBindings(),
        fetchWeixinAccounts(),
        fetchFeishuAccounts(),
        fetchWecomAccounts(),
        fetchDingtalkAccounts(),
        fetchEmailBinding(),
      ]);
      // 合并一次 set，减少渲染次数；五平台明细以独立接口为准。
      const merged: ChannelStatusSnapshot =
        typeof s.weixinAccounts === "number" && s.weixinAccounts !== w.length
          ? { ...s, weixinAccounts: w.length, feishuAccounts: f.length, wecomAccounts: c.length, dingtalkAccounts: d.length, emailBindings: e ? 1 : 0 }
          : s.feishuAccounts !== f.length || s.wecomAccounts !== c.length || s.dingtalkAccounts !== d.length || (s.emailBindings ?? 0) !== (e ? 1 : 0)
            ? { ...s, feishuAccounts: f.length, wecomAccounts: c.length, dingtalkAccounts: d.length, emailBindings: e ? 1 : 0 }
            : s;
      setStatus((prev) => (JSON.stringify(prev) === JSON.stringify(merged) ? prev : merged));
      setBindings((prev) => (JSON.stringify(prev) === JSON.stringify(b) ? prev : b));
      setWeixinAccounts((prev) => {
        const sig = (xs: WeixinAccount[]) => xs.map((x) => x.accountId).join(",");
        return sig(prev) === sig(w) && prev.length === w.length ? prev : w;
      });
      setFeishuAccounts((prev) => {
        const sig = (xs: FeishuAccount[]) => xs.map((x) => x.accountId).join(",");
        return sig(prev) === sig(f) && prev.length === f.length ? prev : f;
      });
      setWecomAccounts((prev) => {
        const sig = (xs: WecomAccount[]) => xs.map((x) => x.accountId).join(",");
        return sig(prev) === sig(c) && prev.length === c.length ? prev : c;
      });
      setDingtalkAccounts((prev) => {
        const sig = (xs: DingtalkAccount[]) => xs.map((x) => x.accountId).join(",");
        return sig(prev) === sig(d) && prev.length === d.length ? prev : d;
      });
      setEmailBound((prev) => {
        const next = !!e;
        return prev === next ? prev : next;
      });
      setLoadError(null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  // 稳定回调传给各弹窗，避免内联函数每渲染都变触发子 effect 循环。
  const handleWeixinChanged = useCallback((list: WeixinAccount[]) => {
    setWeixinAccounts((prev) => {
      const sig = (xs: WeixinAccount[]) => xs.map((x) => x.accountId).join(",");
      return sig(prev) === sig(list) && prev.length === list.length ? prev : list;
    });
  }, []);

  const handleFeishuChanged = useCallback((list: FeishuAccount[]) => {
    setFeishuAccounts((prev) => {
      const sig = (xs: FeishuAccount[]) => xs.map((x) => x.accountId).join(",");
      return sig(prev) === sig(list) && prev.length === list.length ? prev : list;
    });
  }, []);

  const handleWecomChanged = useCallback((list: WecomAccount[]) => {
    setWecomAccounts((prev) => {
      const sig = (xs: WecomAccount[]) => xs.map((x) => x.accountId).join(",");
      return sig(prev) === sig(list) && prev.length === list.length ? prev : list;
    });
  }, []);

  const handleDingtalkChanged = useCallback((list: DingtalkAccount[]) => {
    setDingtalkAccounts((prev) => {
      const sig = (xs: DingtalkAccount[]) => xs.map((x) => x.accountId).join(",");
      return sig(prev) === sig(list) && prev.length === list.length ? prev : list;
    });
  }, []);

  const handleEmailChanged = useCallback(() => {
    void (async () => {
      const b = await fetchEmailBinding().catch(() => null);
      setEmailBound(!!b);
    })();
  }, []);

  useEffect(() => {
    void refresh();
    const t = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(t);
  }, [refresh]);

  useEffect(() => {
    void listWorkspaces().then(setWorkspaces).catch(() => setWorkspaces([]));
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 2600);
    return () => window.clearTimeout(t);
  }, [toast]);

  // 同平台绑定才算已连接：老数据无 platform 视为未归属，不计入任何卡。
  function platformBindings(id: string): ChannelBinding[] {
    const want = id === "wechat" ? "weixin" : id;
    if (id === "lark") return bindings.filter((b) => b.platform === "lark" || b.platform === "feishu");
    return bindings.filter((b) => b.platform === want);
  }

  function isConnected(id: string): boolean {
    if (!status?.connected) return false;
    if (isWeixin(id)) return weixinAccounts.length > 0;
    if (id === "feishu" || id === "lark") return feishuAccounts.length > 0;
    if (id === "wecom") return wecomAccounts.length > 0;
    if (id === "dingtalk" || id === "ding" || id === "dd") return dingtalkAccounts.length > 0;
    if (id === "email") return emailBound;
    return platformBindings(id).length > 0;
  }

  async function handleDisconnect(config: ChannelCardConfig) {
    if (isWeixin(config.id)) {
      // 微信解绑=删账号（轮询自停，token/游标同步清理）。
      const target = weixinAccounts[0]?.accountId ?? "";
      if (!target) return;
      try {
        await deleteWeixinAccount(target);
        setToast({ message: `已解绑微信账号 ${target}` });
        void refresh();
      } catch (e) {
        setToast({ message: e instanceof Error ? e.message : String(e), error: true });
      }
      return;
    }
    if (config.id === "feishu" || config.id === "lark") {
      const target = feishuAccounts[0]?.accountId ?? "";
      if (!target) return;
      try {
        await deleteFeishuAccount(target);
        setToast({ message: `已解绑飞书账号 ${target}` });
        void refresh();
      } catch (e) {
        setToast({ message: e instanceof Error ? e.message : String(e), error: true });
      }
      return;
    }
    if (config.id === "wecom") {
      const target = wecomAccounts[0]?.accountId ?? "";
      if (!target) return;
      try {
        await deleteWecomAccount(target);
        setToast({ message: `已解绑企微账号 ${target}` });
        void refresh();
      } catch (e) {
        setToast({ message: e instanceof Error ? e.message : String(e), error: true });
      }
      return;
    }
    if (config.id === "dingtalk" || (config.id as string) === "ding" || (config.id as string) === "dd") {
      const target = dingtalkAccounts[0]?.accountId ?? "";
      if (!target) return;
      try {
        await deleteDingtalkAccount(target);
        setToast({ message: `已解绑钉钉账号 ${target}` });
        void refresh();
      } catch (e) {
        setToast({ message: e instanceof Error ? e.message : String(e), error: true });
      }
      return;
    }
    if (config.id === "email") {
      try {
        await deleteEmailBinding();
        setToast({ message: "已解绑收件邮箱" });
        void refresh();
      } catch (e) {
        setToast({ message: e instanceof Error ? e.message : String(e), error: true });
      }
      return;
    }
    // 后端本期无解绑 REST：用入站 /reset 清掉该 chat 的 thread，下条消息重建（Binding 记录保留）。
    // 取同平台首条（无同平台绑定时不显示解绑按钮，不会走到这里）。
    const target = platformBindings(config.id)[0]?.chatId ?? `${config.id}-chat`;
    try {
      await postChannelWebhook(config.id, { chatId: target, userId: "web-debug", text: "/reset", messageId: `web-unbind-${Date.now()}` });
      setToast({ message: `已重置 ${config.title}（thread 已清空，下条消息重建）` });
      void refresh();
    } catch (e) {
      setToast({ message: e instanceof Error ? e.message : String(e), error: true });
    }
  }

  const configs = listChannelConfigs();

  return (
    <div className="personal-page">
      <div className="personal-page__header">
        <div className="personal-page__title-row">
          <h3>渠道绑定</h3>
        </div>
        <div className="muted">
          {loadError
            ? `状态加载失败：${loadError}`
            : status
              ? `网关 ${status.connected ? "已连接" : "未连接"} · 绑定 ${bindings.length} 个 · 微信 ${weixinAccounts.length} 个 · 飞书 ${feishuAccounts.length} 个 · 企微 ${wecomAccounts.length} 个 · 钉钉 ${dingtalkAccounts.length} 个 · 邮箱 ${emailBound ? "已绑" : "未绑"}`
              : "加载中…"}
        </div>
      </div>
      <div className="personal-page__list">
        {configs.map((c) => (
          <ChannelCard
            key={c.id}
            config={c}
            connected={c.enabled && isConnected(c.id)}
            onConfigure={() => {
              if (isWeixin(c.id)) {
                setShowWeixin(true);
                return;
              }
              if (c.id === "feishu" || c.id === "lark") {
                setShowFeishu(true);
                return;
              }
              if (c.id === "wecom") {
                setShowWecom(true);
                return;
              }
              if (c.id === "dingtalk" || (c.id as string) === "ding" || (c.id as string) === "dd") {
                setShowDingtalk(true);
                return;
              }
              if (c.id === "email") {
                setShowEmail(true);
                return;
              }
              setDialogChannel(c);
            }}
            onDisconnect={() => void handleDisconnect(c)}
          />
        ))}
      </div>
      <div className="personal-page__header">
        <div className="personal-page__title-row">
          <h3>渠道对话工作区</h3>
        </div>
        <div className="personal-page__desc">
          重启后生效。
        </div>
      </div>
      <div className="personal-page__list">
        {bindings.length === 0 && <div className="personal-page__empty">暂无绑定，先在 IM 里发一条消息建绑定。</div>}
        {bindings.map((b) => {
          const wsName = workspaces.find((w) => w.cwd === (b.cwd ?? ""))?.name;
          const threadShort = b.threadId
            ? b.threadId.length > 12
              ? `${b.threadId.slice(0, 8)}…${b.threadId.slice(-4)}`
              : b.threadId
            : "(none)";
          return (
          <div key={b.chatId} className="personal-page__binding-row">
            <div className="personal-page__binding-main">
              <div className="personal-page__binding-title" title={b.chatId}>
                {b.chatId}
              </div>
              <div className="personal-page__binding-sub">
                <span className="personal-page__binding-platform">{b.platform ?? "未归属"}</span>
                <span className="personal-page__binding-thread" title={b.threadId ?? ""}>
                  {threadShort}
                </span>
                {wsName ? <span className="personal-page__binding-wsname">{wsName}</span> : null}
              </div>
              {!workspaces.some((w) => w.cwd === (b.cwd ?? "")) && b.cwd && (
                <div className="personal-page__binding-warn">当前：{b.cwd}（不在工作区列表，仍有效）</div>
              )}
            </div>
            <div className="personal-page__binding-ws-field">
              <span className="personal-page__binding-ws-label">工作区</span>
              {(() => {
                const custom = b.cwd && b.cwd !== "" && !workspaces.some((w) => w.cwd === (b.cwd ?? ""));
                const rowItems: DropdownSelectItem[] = custom
                  ? [
                      ...workspaceSelectItems,
                      {
                        id: b.cwd ?? "",
                        label: b.cwd ?? "",
                        description: "不在工作区列表，仍有效",
                        icon: { kind: "initial" as const, value: b.cwd ?? "" },
                      },
                    ]
                  : workspaceSelectItems;
                return (
                  <DropdownSelect
                    variant="form-select"
                    fullWidth
                    searchable={false}
                    placeholder="选择工作区"
                    value={b.cwd ?? ""}
                    items={rowItems}
                    disabled={savingCwd === b.chatId}
                    onChange={(d) => handleWsChange(b.chatId, d.value)}
                  />
                );
              })()}
            </div>
          </div>
          );
        })}
      </div>
      {dialogChannel && (
        <ChannelBindDialog
          config={dialogChannel}
          onClose={() => setDialogChannel(null)}
          onSent={(reply) => {
            setToast({ message: `调试回执：${reply}` });
            void refresh();
          }}
        />
      )}
      {showWeixin && (
        <WeixinBindDialog onClose={() => setShowWeixin(false)} onChanged={handleWeixinChanged} />
      )}
      {showFeishu && (
        <FeishuBindDialog
          onClose={() => {
            setShowFeishu(false);
            void refresh();
          }}
          onChanged={handleFeishuChanged}
        />
      )}
      {showWecom && (
        <WecomBindDialog
          onClose={() => {
            setShowWecom(false);
            void refresh();
          }}
          onChanged={handleWecomChanged}
        />
      )}
      {showDingtalk && (
        <DingtalkBindDialog
          onClose={() => {
            setShowDingtalk(false);
            void refresh();
          }}
          onChanged={handleDingtalkChanged}
        />
      )}
      {showEmail && (
        <EmailBindDialog
          onClose={() => {
            setShowEmail(false);
            void refresh();
          }}
          onChanged={handleEmailChanged}
        />
      )}
      {toast && (
        <div className={`personal-page__toast${toast.error ? " personal-page__toast--error" : ""}`}>{toast.message}</div>
      )}
    </div>
  );
}
