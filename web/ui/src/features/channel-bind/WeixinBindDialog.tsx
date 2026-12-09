// 微信扫码直连弹窗：二维码展示 + 串行轮询 + 配对码 + 账号列表/解绑。
// 后端：POST /api/channels/weixin/qrcode 取码，GET …/qrcode/{key} 单次长轮询，
// POST …/verify 提交配对码，GET/DELETE …/accounts 管账号。token 永不下发。
import { useCallback, useEffect, useRef, useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import {
  deleteWeixinAccount,
  fetchWeixinAccounts,
  fetchWeixinQrPoll,
  fetchWeixinQrStart,
  postWeixinQrVerify,
} from "../../entities/channel/api";
import type { WeixinAccount } from "../../entities/channel/types";
import { Button } from "../../shared/ui-kit/Button";
import { Input } from "../../shared/ui-kit/Input";
import { Loading } from "../../shared/ui-kit/Loading";
import { Modal } from "../../shared/ui-kit/Modal";
import "./channel-bind.css";

export function WeixinBindDialog({
  onClose,
  onChanged,
}: {
  onClose: () => void;
  onChanged: (accounts: WeixinAccount[]) => void;
}) {
  const [accounts, setAccounts] = useState<WeixinAccount[]>([]);
  const [loading, setLoading] = useState(true);
  const [sessionKey, setSessionKey] = useState("");
  const [qrcodeUrl, setQrcodeUrl] = useState("");
  const [statusMsg, setStatusMsg] = useState("");
  const [verifyMode, setVerifyMode] = useState(false);
  const [verifyCode, setVerifyCode] = useState("");
  const [polling, setPolling] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // onChanged 用 ref 承接，避免父组件内联函数每渲染都变导致本 effect 循环刷 /accounts。
  const onChangedRef = useRef(onChanged);
  useEffect(() => {
    onChangedRef.current = onChanged;
  }, [onChanged]);
  const fetchingRef = useRef(false);

  const refreshAccounts = useCallback(async () => {
    if (fetchingRef.current) return [];
    fetchingRef.current = true;
    try {
      const list = await fetchWeixinAccounts();
      if (!mounted.current) return list;
      setAccounts((prev) => {
        const sig = (xs: WeixinAccount[]) => xs.map((x) => x.accountId).join(",");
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
    // 仅首挂载拉一次；后续由扫码确认/解绑显式刷新，不跟随父渲染循环。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /** 串行轮询：上一次返回后才发下一次，避免并发堆积。 */
  async function pollLoop(key: string) {
    while (mounted.current) {
      let res;
      try {
        res = await fetchWeixinQrPoll(key);
      } catch (e) {
        if (!mounted.current) return;
        setError(e instanceof Error ? e.message : String(e));
        setPolling(false);
        return;
      }
      if (!mounted.current) return;
      const status = res.status ?? "";
      if (status === "confirmed") {
        setStatusMsg(res.message ?? "已连接到微信。");
        setVerifyMode(false);
        setPolling(false);
        await refreshAccounts();
        return;
      }
      if (status === "binded_redirect") {
        setStatusMsg(res.message ?? "已连接过此微信，无需重复连接。");
        setVerifyMode(false);
        setPolling(false);
        await refreshAccounts();
        return;
      }
      if (status === "need_verifycode") {
        setStatusMsg(res.message ?? "请输入手机微信显示的数字。");
        setVerifyMode(true);
        setPolling(false);
        return;
      }
      if (status === "expired" && res.qrcodeUrl) {
        setQrcodeUrl(res.qrcodeUrl);
        setStatusMsg(res.message ?? "二维码已刷新，请重新扫描。");
        continue;
      }
      if (status === "expired" || status === "gone" || status === "error") {
        setStatusMsg(res.message ?? "登录已结束，请重新发起。");
        setVerifyMode(false);
        setPolling(false);
        if (!res.qrcodeUrl) setSessionKey("");
        return;
      }
      setStatusMsg(res.message ?? "等待扫码…");
      // 后端单次长轮询正常 hold 约 35s；若即时返回（会话丢失等）加 1s 再查，防空转刷接口。
      await new Promise((r) => setTimeout(r, 1000));
    }
  }

  async function handleStart() {
    setError(null);
    setVerifyMode(false);
    setVerifyCode("");
    setPolling(true);
    setStatusMsg("正在获取二维码…");
    try {
      const { sessionKey: key, qrcodeUrl: url, message } = await fetchWeixinQrStart();
      if (!mounted.current) return;
      if (!key || !url) {
        setError("取码失败：服务端返回为空");
        setPolling(false);
        return;
      }
      setSessionKey(key);
      setQrcodeUrl(url);
      setStatusMsg(message ?? "用手机微信扫描二维码确认连接。");
      await pollLoop(key);
    } catch (e) {
      if (!mounted.current) return;
      setError(e instanceof Error ? e.message : String(e));
      setPolling(false);
    }
  }

  async function handleVerify() {
    if (!sessionKey || !verifyCode.trim()) return;
    setError(null);
    try {
      await postWeixinQrVerify(sessionKey, verifyCode.trim());
      setVerifyCode("");
      setVerifyMode(false);
      setPolling(true);
      setStatusMsg("已提交，继续等待确认…");
      await pollLoop(sessionKey);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function handleUnbind(id: string) {
    setError(null);
    try {
      await deleteWeixinAccount(id);
      await refreshAccounts();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <Modal
      open
      mode="info"
      title="扫码连接微信助手"
      width="560px"
      onCancel={onClose}
      footer={
        <>
          <Button onClick={onClose}>关闭</Button>
          {verifyMode ? (
            <Button type="primary" onClick={() => void handleVerify()}>
              提交数字
            </Button>
          ) : !polling ? (
            <Button type="primary" onClick={() => void handleStart()}>
              {accounts.length > 0 ? "新增扫码" : "扫码连接"}
            </Button>
          ) : (
            <Button type="primary" disabled>
              等待中…
            </Button>
          )}
        </>
      }
    >
      <div className="channel-modal__body">
        <p className="channel-modal__desc">
          手机微信扫码确认后自动登录，多次扫码同号只保留最新账号。扫码完成后微信发消息即自动回复。
        </p>
        {loading ? (
          <Loading text="加载中…" />
        ) : (
          <>
            {accounts.length > 0 && (
              <div className="channel-modal__accounts">
                {accounts.map((a) => (
                  <div key={a.accountId} className="channel-modal__account-row">
                    <span>
                      {a.accountId}
                      {a.userId ? `（${a.userId}）` : ""}
                    </span>
                    <Button size="small" onClick={() => void handleUnbind(a.accountId)}>
                      解绑
                    </Button>
                  </div>
                ))}
              </div>
            )}
            {sessionKey && qrcodeUrl ? (
              <>
                <div className="channel-modal__qr">
                  <QRCodeSVG value={qrcodeUrl} size={220} />
                </div>
                <p className="channel-modal__desc">{statusMsg || "等待扫码…"}</p>
                <p className="channel-modal__desc channel-modal__qr-code">扫码内容：{qrcodeUrl}</p>
                {verifyMode && (
                  <label className="channel-modal__field">
                    <span>手机端数字</span>
                    <Input
                      value={verifyCode}
                      placeholder="输入手机微信显示的数字"
                      onChange={({ value }) => setVerifyCode(value)}
                    />
                  </label>
                )}
                {error && <div className="error">{error}</div>}
              </>
            ) : (
              <>
                {accounts.length === 0 && <p className="channel-modal__desc">尚未连接任何微信账号。</p>}
                {error && <div className="error">{error}</div>}
              </>
            )}
          </>
        )}
      </div>
    </Modal>
  );
}
