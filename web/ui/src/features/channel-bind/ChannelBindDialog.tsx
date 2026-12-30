// 渠道配置弹窗（React 重写，对标源 channel-register-dialog.ts 表单语义）。
// 微信/飞书/企微/钉钉/邮箱已走独立弹窗（扫码/凭据+WS·Stream 常驻/SMTP+验证码），这里只留 lark/mock 调试入口。
// 后端：POST /api/channels/webhook/{platform}（mock 干跑链路 + 飞书 challenge 回包已就绪）。
import { useEffect, useState } from "react";
import { fetchChannelBinding, postChannelWebhook, updateChannelBindingCwd } from "../../entities/channel/api";
import { listWorkspaces } from "../../api/workspaces";
import type { Workspace } from "../../api/types";
import type { ChannelCardConfig, ChannelKind } from "../../entities/channel/types";
import { Button } from "../../shared/ui-kit/Button";
import { DropdownSelect } from "../../shared/ui-kit/DropdownSelect";
import { Input } from "../../shared/ui-kit/Input";
import { Modal } from "../../shared/ui-kit/Modal";
import "./channel-bind.css";

const DEBUG_PLATFORMS: ChannelKind[] = ["lark", "mock"];

export function ChannelBindDialog({
  config,
  onClose,
  onSent,
}: {
  config: ChannelCardConfig;
  onClose: () => void;
  onSent: (reply: string) => void;
}) {
  const platform = config.id;
  const debuggable = (DEBUG_PLATFORMS as string[]).includes(platform);
  const [chatId, setChatId] = useState(`${platform}-chat`);
  const [text, setText] = useState(platform === "mock" ? "mock: hello" : "你好");
  const [sending, setSending] = useState(false);
  const [result, setResult] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [cwd, setCwd] = useState("");
  const [cwdLoaded, setCwdLoaded] = useState(false);
  const [savingCwd, setSavingCwd] = useState(false);

  useEffect(() => {
    let cancelled = false;
    void listWorkspaces()
      .then((list) => {
        if (!cancelled) setWorkspaces(list);
      })
      .catch(() => {
        if (!cancelled) setWorkspaces([]);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    setCwdLoaded(false);
    const id = chatId.trim();
    if (!id) {
      setCwd("");
      setCwdLoaded(true);
      return;
    }
    let cancelled = false;
    void fetchChannelBinding(id)
      .then((b) => {
        if (!cancelled) {
          setCwd(b.cwd ?? "");
          setCwdLoaded(true);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setCwd("");
          setCwdLoaded(true);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [chatId]);

  async function handleSend() {
    if (!debuggable || sending) return;
    setSending(true);
    setError(null);
    try {
      const res = await postChannelWebhook(platform, {
        chatId,
        userId: "web-debug",
        text,
        messageId: `web-${Date.now()}`,
      });
      const reply = res.deduplicated ? "(duplicate, deduped)" : (res.reply ?? "(empty reply)");
      setResult(reply);
      onSent(reply);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  }

  return (
    <Modal
      open
      mode="info"
      title={`调试${config.title}`}
      width="560px"
      onCancel={onClose}
      footer={
        <>
          <Button onClick={onClose}>关闭</Button>
          {debuggable && (
            <Button type="primary" loading={sending} disabled={sending} onClick={() => void handleSend()}>
              {sending ? "发送中…" : "发送调试消息"}
            </Button>
          )}
        </>
      }
    >
      <div className="channel-modal__body">
        <p className="channel-modal__desc">
          {debuggable
            ? `入站统一入口 POST /api/channels/webhook/${platform}（mock 干跑链路已就绪）。`
            : "该渠道二期未接入，当前仅占位展示。"}
        </p>
        {debuggable && (
          <>
            <label className="channel-modal__field">
              <span>chatId</span>
              <Input value={chatId} placeholder="feishu-chat" onChange={({ value }) => setChatId(value)} />
            </label>
            <label className="channel-modal__field">
              <span>工作区（新线程 thread/start 必带 cwd，缺省回退默认；切换后需 /reset 重建）</span>
              <DropdownSelect
                variant="form-select"
                fullWidth
                searchable={false}
                panelZIndex={1100}
                placeholder="默认工作区"
                value={cwd}
                items={[
                  { id: "", label: "默认工作区" },
                  ...workspaces.map((w) => ({
                    id: w.cwd,
                    label: `${w.name}（${w.cwd}）`,
                    description: w.cwd,
                  })),
                ]}
                disabled={!cwdLoaded || savingCwd}
                onChange={(d) => setCwd(d.value)}
              />
            </label>
            <div className="channel-modal__check">
              <Button
                size="small"
                disabled={!cwdLoaded || savingCwd || !chatId.trim()}
                loading={savingCwd}
                onClick={() => {
                  const id = chatId.trim();
                  if (!id || savingCwd) return;
                  setSavingCwd(true);
                  setError(null);
                  void updateChannelBindingCwd(id, cwd)
                    .then(() => setResult(`工作区已保存：${cwd || "默认工作区"}（/reset 后生效）`))
                    .catch((e) => setError(e instanceof Error ? e.message : String(e)))
                    .finally(() => setSavingCwd(false));
                }}
              >
                {savingCwd ? "保存中…" : "保存工作区"}
              </Button>
            </div>
            <label className="channel-modal__field">
              <span>text</span>
              <textarea className="channel-modal__textarea" value={text} onChange={(e) => setText(e.target.value)} rows={3} />
            </label>
            {error && <div className="error">{error}</div>}
            {result && <div className="channel-modal__reply">{result}</div>}
          </>
        )}
      </div>
    </Modal>
  );
}
