// 钉钉配置弹窗：Client ID + Client Secret 注册（直调 accessToken 校验）+ 账号列表/解绑。
// 后端：POST/GET/DELETE /api/channels/dingtalk/accounts。secret 永不下发。
// 企业内部机器人需开 Stream 模式（本弹窗注册即起 Stream 长连接，无需公网 IP）。
import { useCallback, useEffect, useRef, useState } from "react";
import {
  deleteDingtalkAccount,
  fetchDingtalkAccounts,
  postDingtalkAccount,
} from "../../entities/channel/api";
import type { DingtalkAccount } from "../../entities/channel/types";
import { Button } from "../../shared/ui-kit/Button";
import { Input } from "../../shared/ui-kit/Input";
import { Loading } from "../../shared/ui-kit/Loading";
import { Modal } from "../../shared/ui-kit/Modal";
import "./channel-bind.css";

export function DingtalkBindDialog({
  onClose,
  onChanged,
}: {
  onClose: () => void;
  onChanged: (accounts: DingtalkAccount[]) => void;
}) {
  const [accounts, setAccounts] = useState<DingtalkAccount[]>([]);
  const [loading, setLoading] = useState(true);
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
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
      const list = await fetchDingtalkAccounts();
      if (!mounted.current) return list;
      setAccounts((prev) => {
        const sig = (xs: DingtalkAccount[]) => xs.map((x) => x.accountId).join(",");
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
    if (!clientId.trim() || !clientSecret.trim()) {
      setError("请填写 Client ID 与 Client Secret。");
      return;
    }
    setSaving(true);
    try {
      await postDingtalkAccount(clientId.trim(), clientSecret.trim());
      if (!mounted.current) return;
      setClientSecret("");
      setInfo("已连接钉钉，Stream 长连接已启动（机器人需开 Stream 模式，无需公网 IP）。");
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
      await deleteDingtalkAccount(accountId);
      setInfo(`已解绑钉钉账号 ${accountId}。`);
      await refreshAccounts();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <Modal
      open
      mode="info"
      title="钉钉集成"
      width="560px"
      onCancel={onClose}
      footer={
        <>
          <Button onClick={onClose}>关闭</Button>
          <Button type="primary" loading={saving} disabled={saving || loading} onClick={() => void handleRegister()}>
            {saving ? "校验连接中…" : "连接钉钉"}
          </Button>
        </>
      }
    >
      <div className="channel-modal__body">
        <p className="channel-modal__desc">
          填企业内部机器人凭证完成校验并启动 Stream 长连接（收消息自动回复，AI Card 流式失败自动降级普通消息）。secret 只存服务端。
        </p>
        {loading ? (
          <Loading text="加载中…" />
        ) : (
          <>
            <label className="channel-modal__field">
              <span>Client ID（AppKey）</span>
              <Input value={clientId} placeholder="dingxxxx" onChange={({ value }) => setClientId(value)} />
            </label>
            <label className="channel-modal__field">
              <span>Client Secret（AppSecret）</span>
              <Input
                type="password"
                value={clientSecret}
                placeholder="应用密钥（开发者后台获取）"
                onChange={({ value }) => setClientSecret(value)}
              />
            </label>
            {accounts.length > 0 && (
              <div className="channel-modal__accounts">
                {accounts.map((a) => (
                  <div key={a.accountId} className="channel-modal__account-row">
                    <span>{a.clientId ?? a.accountId}</span>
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
