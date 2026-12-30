// Home 默认视图（对标 release /home 新建任务页：问候块 + 推荐块原样 + 输入卡 + 分栏）。
// 链路：小Q thread/*；推荐问题点击填入输入框（不直接发送，与 release 一致）。
import { useEffect, useRef, useState } from "react";
import { getWsClient } from "../../api/ws-client";
import { XIAOQ_WS_URL } from "../../api/types";
import { splitModelRef, startThread } from "../../api/xiaoq";
import { legacyToPresetId, presetToThreadStart } from "../../api/xiaoq";
import { navigate } from "../../app/routing";
import { currentWorkspace, useWebStore } from "../../app/store";
import { HomeGreeting } from "./HomeGreeting";
import { HomeExamples } from "./HomeExamples";
import { Composer, type ComposerHandle } from "../../features/composer/Composer";
import { stripComposerTags } from "../../shared/lib/composerTags";
import { HomeCronList } from "./components/HomeCronList";
import "./home-widgets.css";

export function HomeLanding() {
  const { workspaces, currentWorkspaceId, preferredModel, upsertLocalThread, setActiveThreadId, preferredPreset, preferredSandbox, preferredApprovalPolicy } =
    useWebStore();
  const ws = currentWorkspace(workspaces, currentWorkspaceId);
  const pendingExpert = useWebStore((s) => s.pendingExpert);
  const setPendingExpert = useWebStore((s) => s.setPendingExpert);
  const pendingSkill = useWebStore((s) => s.pendingSkill);
  const setPendingSkill = useWebStore((s) => s.setPendingSkill);
  const pendingHomeText = useWebStore((s) => s.pendingHomeText);
  const setPendingHomeText = useWebStore((s) => s.setPendingHomeText);
  const [sending, setSending] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const composerRef = useRef<ComposerHandle | null>(null);

  // 跳 home 预填消费（对源 _consumeExpertFromHomeRoute + _consumeHomeDraft）：
  // 专家优先；技能+文本组合时先挂 chip 再追加文本，避免 insertText 覆盖 chip。
  useEffect(() => {
    if (!pendingExpert && !pendingSkill && !pendingHomeText) return;
    const t = requestAnimationFrame(() => {
      if (pendingExpert) {
        composerRef.current?.insertExpert(pendingExpert);
        setPendingExpert(null);
        // 专家+示例提问组合：先挂专家 chip 再追加提问文本（对标技能 chip+文本）。
        if (pendingHomeText?.text) {
          composerRef.current?.appendText(pendingHomeText.text ? ` ${pendingHomeText.text}` : "");
          setPendingHomeText(null);
        }
        return;
      }
      if (pendingSkill && pendingHomeText) {
        composerRef.current?.insertSkill(pendingSkill);
        // chip 后追加文本（示例提问：chip + 提示词）。
        composerRef.current?.appendText(pendingHomeText.text ? ` ${pendingHomeText.text}` : "");
        setPendingSkill(null);
        setPendingHomeText(null);
        return;
      }
      if (pendingSkill) {
        composerRef.current?.insertSkill(pendingSkill);
        setPendingSkill(null);
        return;
      }
      if (pendingHomeText) {
        composerRef.current?.insertTextWithCursor(pendingHomeText.text, pendingHomeText.cursorAfter);
        setPendingHomeText(null);
      }
    });
    return () => cancelAnimationFrame(t);
  }, [pendingExpert, pendingSkill, pendingHomeText, setPendingExpert, setPendingSkill, setPendingHomeText]);

  /** 推荐问题 → 填入输入框（不直接发送，用户再点发送；与 release handleExampleSelect 一致） */
  function handleExampleSelect(q: string) {
    // Quill 底层：替换全文并聚焦（对齐源 insertRichText 语义）。
    requestAnimationFrame(() => composerRef.current?.insertText(q));
  }

  async function send(raw: string) {
    const value = raw.trim();
    if (!value || sending) return;
    if (!ws) {
      setErr("先在左侧新建/选择工作区，再开始任务");
      return;
    }
    setSending(true);
    setErr(null);
    try {
      const presetId = preferredPreset ?? legacyToPresetId(preferredSandbox, preferredApprovalPolicy);
      const { sandbox, approvalPolicy } = presetToThreadStart(presetId);
      const { id, thread } = await startThread(ws.cwd, preferredModel, { sandbox, approvalPolicy });
      const split = splitModelRef(preferredModel ?? undefined);
      upsertLocalThread({
        id,
        preview: stripComposerTags(value).slice(0, 40),
        cwd: ws.cwd,
        updated_at: thread?.updated_at ?? Date.now(),
        recency_at: thread?.recency_at ?? thread?.updated_at ?? Date.now(),
        model: thread?.model ?? split.model ?? preferredModel,
        ...(split.provider ? { model_provider: split.provider } : {}),
      });
      const finishSend = useWebStore.getState().beginThreadSend(id);
      setActiveThreadId(id);
      composerRef.current?.clear();
      navigate("chat");
      // 先建 thread 再 turn/start，首问与后续提问共享列表状态。
      try {
        const c = getWsClient(XIAOQ_WS_URL);
        // 握手幂等（并发去重），已握手直接复用。
        if (!c.handshaken) {
          if (!c.connected) await c.connect();
          await c.initialize();
        }
        await c.turnStart(id, value);
        finishSend(null);
      } catch {
        finishSend("failed");
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  }

  return (
    <div className="home-task">
      <div className="home-task__bg" aria-hidden="true">
        <div className="home-task__bg-image" />
        <div className="home-task__bg-decor" />
      </div>
      <div className="home-task__scroll">
        <div className="home-task__col">
          <HomeGreeting name={null} />

          <div className="home-task__examples">
            <HomeExamples onQuestionSelect={handleExampleSelect} />
          </div>

          <div className="home-task__input">
            <Composer
              ref={composerRef}
              sending={sending}
              clearOnSend={false}
              onSend={(v) => void send(v)}
            />
            {err && <div className="error">{err}</div>}
          </div>

          <div className="home-task__modules home-task__modules--full">
            <div className="home-task__modules-left home-task__modules-left--full">
              <HomeCronList />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
