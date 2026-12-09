// 邮箱集成弹窗：系统 SMTP 发信配置（连通校验落盘，密码永不回显）+ 收件邮箱验证码绑定。
// 后端：GET/POST /api/channels/email/config，GET /api/channels/email/binding，
// POST /api/channels/email/code，POST /api/channels/email/verify，DELETE /api/channels/email/binding。
// 纯出站：定时任务/对话结果单封多附件推送，无入站。
import { useCallback, useEffect, useRef, useState } from "react";
import {
  deleteEmailBinding,
  fetchEmailBinding,
  fetchEmailConfig,
  postEmailCode,
  postEmailConfig,
  postEmailVerify,
} from "../../entities/channel/api";
import type { EmailBinding, EmailSmtpConfig } from "../../entities/channel/types";
import { Button } from "../../shared/ui-kit/Button";
import { Input } from "../../shared/ui-kit/Input";
import { Loading } from "../../shared/ui-kit/Loading";
import { Modal } from "../../shared/ui-kit/Modal";
import { Switch } from "../../shared/ui-kit/Switch";
import "./channel-bind.css";

export function EmailBindDialog({
  onClose,
  onChanged,
}: {
  onClose: () => void;
  onChanged: () => void;
}) {
  const [smtp, setSmtp] = useState<EmailSmtpConfig | null>(null);
  const [binding, setBinding] = useState<EmailBinding | null>(null);
  const [loading, setLoading] = useState(true);
  const [host, setHost] = useState("");
  const [port, setPort] = useState("465");
  const [secure, setSecure] = useState(true);
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [fromName, setFromName] = useState("WarrenQ F1");
  const [email, setEmail] = useState("");
  const [code, setCode] = useState("");
  const [saving, setSaving] = useState(false);
  const [sending, setSending] = useState(false);
  const [verifying, setVerifying] = useState(false);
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

  const refresh = useCallback(async () => {
    try {
      const [c, b] = await Promise.all([fetchEmailConfig(), fetchEmailBinding()]);
      if (!mounted.current) return;
      setSmtp(c);
      setBinding(b);
      if (c.host && !host) {
        setHost(c.host);
        setPort(String(c.port || 465));
        setSecure(c.secure);
      }
      onChangedRef.current();
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    }
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    void (async () => {
      setLoading(true);
      await refresh();
      if (mounted.current) setLoading(false);
    })();
  }, [refresh]);

  async function handleSaveSmtp() {
    if (saving) return;
    setError(null);
    setInfo("");
    if (!host.trim() || !user.trim() || !pass) {
      setError("请填写 SMTP 服务器、发信账号与授权密码。");
      return;
    }
    setSaving(true);
    try {
      const next = await postEmailConfig({
        host: host.trim(),
        port: Number(port) || 587,
        secure,
        user: user.trim(),
        pass,
        fromName: fromName.trim() || undefined,
      });
      if (!mounted.current) return;
      setSmtp(next);
      setPass("");
      setInfo("SMTP 已连通并保存（密码仅存服务端）。");
      onChangedRef.current();
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mounted.current) setSaving(false);
    }
  }

  async function handleSendCode() {
    if (sending) return;
    setError(null);
    setInfo("");
    if (!email.trim()) {
      setError("请填写收件邮箱。");
      return;
    }
    setSending(true);
    try {
      await postEmailCode(email.trim());
      if (!mounted.current) return;
      setInfo(`验证码已发送至 ${email.trim()}（5 分钟有效）。`);
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mounted.current) setSending(false);
    }
  }

  async function handleVerify() {
    if (verifying) return;
    setError(null);
    setInfo("");
    if (!email.trim() || !code.trim()) {
      setError("请填写收件邮箱与验证码。");
      return;
    }
    setVerifying(true);
    try {
      const b = await postEmailVerify(email.trim(), code.trim());
      if (!mounted.current) return;
      setBinding(b);
      setCode("");
      setInfo(`已绑定收件邮箱 ${b?.email ?? email.trim()}，定时推送可投递到该邮箱。`);
      onChangedRef.current();
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mounted.current) setVerifying(false);
    }
  }

  async function handleUnbind() {
    setError(null);
    try {
      await deleteEmailBinding();
      if (!mounted.current) return;
      setBinding(null);
      setInfo("已解绑收件邮箱。");
      onChangedRef.current();
    } catch (e) {
      if (mounted.current) setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <Modal
      open
      mode="info"
      title="邮箱集成"
      width="560px"
      onCancel={onClose}
      footer={
        <>
          <Button onClick={onClose}>关闭</Button>
          {!binding && (
            <Button loading={sending} disabled={sending || loading} onClick={() => void handleSendCode()}>
              {sending ? "发送中…" : "发验证码"}
            </Button>
          )}
          {!binding && (
            <Button loading={verifying} disabled={verifying || loading} onClick={() => void handleVerify()}>
              {verifying ? "校验中…" : "验证并绑定"}
            </Button>
          )}
          <Button type="primary" loading={saving} disabled={saving || loading} onClick={() => void handleSaveSmtp()}>
            {saving ? "校验连接中…" : "保存 SMTP"}
          </Button>
        </>
      }
    >
      <div className="channel-modal__body">
        <p className="channel-modal__desc">
          先配系统 SMTP 发信（连通校验后落盘，密码只存服务端），再验证收件邮箱。定时任务/对话结果走单封多附件邮件推送；纯出站，无入站。
        </p>
        {loading ? (
          <Loading text="加载中…" />
        ) : (
          <>
            <h4 className="channel-modal__section-title">SMTP 发信配置{smtp?.configured ? "（已配置）" : ""}</h4>
            {smtp?.configured && (
              <p className="channel-modal__desc">
                当前：{smtp.host}:{smtp.port} · {smtp.userMasked} · {smtp.secure ? "SSL/TLS" : "STARTTLS/明文"}
                {smtp.fromName ? ` · ${smtp.fromName}` : ""}
              </p>
            )}
            <label className="channel-modal__field">
              <span>SMTP 服务器</span>
              <Input value={host} placeholder="如 smtp.exmail.com" onChange={({ value }) => setHost(value)} />
            </label>
            <label className="channel-modal__field">
              <span>端口</span>
              <Input value={port} placeholder="465" onChange={({ value }) => setPort(value)} />
            </label>
            <label className="channel-modal__check">
              <Switch checked={secure} onChange={setSecure} />
              SSL/TLS（465 直连；关闭则走 STARTTLS/明文，多为 587）
            </label>
            <label className="channel-modal__field">
              <span>发信账号</span>
              <Input value={user} placeholder="no-reply@warrenq.com" onChange={({ value }) => setUser(value)} />
            </label>
            <label className="channel-modal__field">
              <span>授权密码</span>
              <Input
                type="password"
                value={pass}
                placeholder="SMTP 授权码/密码（留空不改）"
                onChange={({ value }) => setPass(value)}
              />
            </label>
            <label className="channel-modal__field">
              <span>发件人显示名</span>
              <Input value={fromName} placeholder="WarrenQ F1" onChange={({ value }) => setFromName(value)} />
            </label>
            <h4 className="channel-modal__section-title">收件邮箱{binding ? `（已绑定 ${binding.email}）` : ""}</h4>
            {binding ? (
              <div className="channel-modal__accounts">
                <div className="channel-modal__account-row">
                  <span>{binding.email}</span>
                  <Button size="small" onClick={() => void handleUnbind()}>
                    解绑
                  </Button>
                </div>
              </div>
            ) : (
              <>
                <label className="channel-modal__field">
                  <span>收件邮箱</span>
                  <Input value={email} placeholder="you@example.com" onChange={({ value }) => setEmail(value)} />
                </label>
                <label className="channel-modal__field">
                  <span>验证码</span>
                  <Input value={code} placeholder="6 位数字" onChange={({ value }) => setCode(value)} />
                </label>
              </>
            )}
            {error && <div className="error">{error}</div>}
            {info && <div className="channel-modal__reply">{info}</div>}
          </>
        )}
      </div>
    </Modal>
  );
}
