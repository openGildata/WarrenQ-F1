// 企微配置弹窗：Bot ID + Secret 注册（WS 握手校验）+ 账号列表/解绑。
// 后端：POST/GET/DELETE /api/channels/wecom/accounts。secret 永不下发。
// 智能机器人需在管理后台开启 API 模式并选“长连接”；同一 Bot 保持单连接。
import { useCallback, useEffect, useRef, useState } from "react";
import {
  deleteWecomAccount,
  fetchWecomAccounts,
  postWecomAccount,
} from "../../entities/channel/api";
import type { WecomAccount } from "../../entities/channel/types";
import { Button } from "../../shared/ui-kit/Button";
import { Input } from "../../shared/ui-kit/Input";
import { Loading } from "../../shared/ui-kit/Loading";
import { Modal } from "../../shared/ui-kit/Modal";
import "./channel-bind.css";

export function WecomBindDialog({
  onClose,
  onChanged,
}: {
  onClose: () => void;
  onChanged: (accounts: WecomAccount[]) => void;
}) {
  const [accounts, setAccounts] = useState<WecomAccount[]>([]);
  const [loading, setLoading] = useState(true);
  const [botId, setBotId] = useState("");
  const [secret, setSecret] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState("");
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const onChangedRef = useRef(onChanged);
  useEffect(() => {
    onChangedRef.current = onChanged;
  }, [onChanged]);
  const fetchingRef = useRef(false);

  const refreshAccounts = useCallback(async () => {
    if (fetchingRef.current) return [];
    fetchingRef.current = true;
    try {
      const list = await fetchWecomAccounts();
      if (!mounted.current) return list;
      setAccounts((prev) => {
        const sig = (xs: WecomAccount[]) => xs.map((x) => x.accountId).join(",");
        return sig(prev) === sig(list) && prev.length === list.length ? prev : list;
      });
      onChangedRef.current(list);
      return list;
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
      return [];
    } finally {
      fetchingRef.current = false;
    }
  }, []);

  useEffect(() => {
    void (async () => {
      setLoading(true);
      await refreshAccounts();
      if (mounted.current) setLoading(false);
    })();
    // 仅首挂载拉一次；后续由注册/解绑显式刷新。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function handleRegister() {
    if (saving) return;
    setError(null);
    setInfo("");
    if (!botId.trim() || !secret.trim()) {
      setError("请填写 Bot ID 与 Secret。");
      return;
    }
    setSaving(true);
    try {
      await postWecomAccount(botId.trim(), secret.trim());
      if (!mounted.current) return;
      setSecret("");
      setInfo("已连接企业微信，WS 长连接已启动。");
      await refreshAccounts();
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mounted.current) setSaving(false);
    }
  }

  async function handleDelete(accountId: string) {
    setError(null);
    try {
      await deleteWecomAccount(accountId);
      setInfo(`已解绑企微账号 ${accountId}。`);
      await refreshAccounts();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <Modal
      open
      mode="info"
      title="企业微信集成"
      width="560px"
      onCancel={onClose}
      footer={
        <>
          <Button onClick={onClose}>关闭</Button>
          <Button type="primary" loading={saving} disabled={saving || loading} onClick={() => void handleRegister()}>
            {saving ? "校验连接中…" : "连接企微"}
          </Button>
        </>
      }
    >
      <div className="channel-modal__body">
        <p className="channel-modal__desc">
          填智能机器人 Bot ID + 长连接 Secret 完成握手校验并启动 WS（收消息自动回复 markdown）。 同一 Bot 只保持一条长连接；secret 只存服务端。
        </p>
        {loading ? (
          <Loading text="加载中…" />
        ) : (
          <>
            <label className="channel-modal__field">
              <span>Bot ID</span>
              <Input value={botId} placeholder="企业微信 Bot ID" onChange={({ value }) => setBotId(value)} />
            </label>
            <label className="channel-modal__field">
              <span>App Secret</span>
              <Input
                type="password"
                value={secret}
                placeholder="长连接专用 Secret"
                onChange={({ value }) => setSecret(value)}
              />
            </label>
            {accounts.length > 0 && (
              <div className="channel-modal__accounts">
                {accounts.map((a) => (
                  <div key={a.accountId} className="channel-modal__account-row">
                    <span>{a.botId ?? a.accountId}</span>
                    <Button size="small" onClick={() => void handleDelete(a.accountId)}>
                      解绑
                    </Button>
                  </div>
                ))}
              </div>
            )}
            {error && <div className="error">{error}</div>}
            {info && <div className="channel-modal__reply">{info}</div>}
          </>
        )}
      </div>
    </Modal>
  );
}
