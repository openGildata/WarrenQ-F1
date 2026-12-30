// 分享底栏 + 结果弹窗（对标源 `share-bottom-bar` + 生成后 modal）。
// 纯展示：选择态与生成回调全部经 props 注入，本层无 store、无 WS。
// 选择框已按原项目搬进消息流（`chat-round > .share-checkbox` + `.share-round--selected`），
// 本文件只留底栏 + 结果弹窗，不再另起顶部勾选列表。
// 结果弹窗统一走公用 `Modal`，功能仅复制图片 + 下载图片；
// 成功提示走公用 `Toast`（portal 到 body，不随 Modal 内容滚动消失）。
import { useEffect, useRef, useState } from "react";
import { Modal } from "../../shared/ui-kit/Modal";
import { Toast } from "../../shared/ui-kit/Toast";
import type { ToastKind } from "../../shared/ui-kit/Toast";

interface ShareBarProps {
  total: number;
  selected: ReadonlySet<number>;
  generating: boolean;
  onToggle: (index: number) => void;
  onToggleAll: () => void;
  onGenerate: () => void;
  onCancel: () => void;
}



export function ShareBar({
  total,
  selected,
  generating,
  onToggle,
  onToggleAll,
  onGenerate,
  onCancel,
}: ShareBarProps) {
  void onToggle;
  const allSelected = total > 0 && selected.size === total;
  return (
    <div className="share-bottom-bar-container">
      <div className="share-bottom-bar">
        <div className="share-bottom-bar__left">
          <label className="share-bottom-bar__select-all">
            <input type="checkbox" checked={allSelected} onChange={onToggleAll} />
            <span>全选（{selected.size}/{total}）</span>
          </label>
        </div>
        <div className="share-bottom-bar__actions">
          <button type="button" className="modal-btn modal-btn--secondary" onClick={onCancel}>
            取消
          </button>
          <button
            type="button"
            className="modal-btn modal-btn--primary share-bottom-bar__generate"
            disabled={selected.size === 0 || generating}
            onClick={onGenerate}
          >
            {generating ? "生成中…" : "生成分享图片"}
          </button>
        </div>
      </div>
      {total === 0 && <div className="share-bottom-bar__empty">当前对话暂无可分享的问答轮次</div>}
    </div>
  );
}

interface ShareResultModalProps {
  dataUrl: string;
  fileName: string;
  /** 生成时的 PNG Blob（有则直接复制，无则按 dataUrl 回拉）。 */
  blob?: Blob | null;
  onDownload: () => void;
  onClose: () => void;
}

interface ShareNotice {
  kind: ToastKind;
  text: string;
  seq: number;
}

/** 生成结果弹窗（公用 Modal）：预览 + 复制图片 + 下载 PNG（Blob URL 由父组件持有并负责释放）。 */
export function ShareResultModal({ dataUrl, fileName, blob, onDownload, onClose }: ShareResultModalProps) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "error">("idle");
  const [notice, setNotice] = useState<ShareNotice | null>(null);
  const timer = useRef<number | null>(null);
  const seqRef = useRef(0);
  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  function showNotice(kind: ToastKind, text: string) {
    seqRef.current += 1;
    setNotice({ kind, text, seq: seqRef.current });
  }

  async function copyImage() {
    if (copyState === "copied") return;
    try {
      let imageBlob = blob ?? null;
      if (!imageBlob) {
        const res = await fetch(dataUrl);
        imageBlob = await res.blob();
      }
      const type = imageBlob.type || "image/png";
      const ClipboardItemCtor = (window as unknown as { ClipboardItem?: typeof ClipboardItem })
        .ClipboardItem;
      if (!ClipboardItemCtor || !navigator.clipboard?.write) {
        throw new Error("unsupported");
      }
      await navigator.clipboard.write([new ClipboardItemCtor({ [type]: imageBlob })]);
      setCopyState("copied");
      showNotice("success", "复制成功，可直接粘贴");
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopyState("idle"), 1500);
    } catch {
      setCopyState("error");
      showNotice("error", "复制失败，请重试或使用下载");
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopyState("idle"), 1500);
    }
  }

  function handleDownload() {
    onDownload();
    const name = fileName.trim() || "share.png";
    showNotice("success", `已下载 ${name}，请在下载目录中查看`);
  }

  const copyLabel = copyState === "copied" ? "已复制" : copyState === "error" ? "复制失败" : "复制图片";
  return (
    <>
      <Modal
        open
        title="分享图片已生成"
        width="860px"
        showCancelButton={false}
        confirmText=""
        cancelText=""
        onCancel={onClose}
        footer={
          <>
            <button
              type="button"
              className="modal-btn modal-btn--secondary"
              onClick={() => void copyImage()}
            >
              {copyLabel}
            </button>
            <button type="button" className="modal-btn modal-btn--primary" onClick={handleDownload}>
              下载 PNG
            </button>
          </>
        }
      >
        {/* eslint-disable-next-line @next/next/no-img-element */}
        <img className="share-result__img" src={dataUrl} alt="对话分享长图预览" />
      </Modal>
      <Toast
        key={notice?.seq ?? 0}
        open={notice !== null}
        kind={notice?.kind ?? "success"}
        text={notice?.text ?? ""}
        onClose={() => setNotice(null)}
      />
    </>
  );
}
