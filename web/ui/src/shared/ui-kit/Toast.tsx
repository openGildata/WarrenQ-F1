// 公用瞬态提示（fixed 顶中 + portal 到 body，盖在 Modal 滚动区之上）。
// 样式口径与技能广场 `skills-batch-toast` 一致：白底 40px + 阴影 + 成功绿/失败红图标。
import { useEffect } from "react";
import { createPortal } from "react-dom";

export type ToastKind = "success" | "error" | "info";

export interface ToastProps {
  open: boolean;
  text: string;
  kind?: ToastKind;
  durationMs?: number;
  onClose?: () => void;
}

function ToastIcon({ kind }: { kind: ToastKind }) {
  if (kind === "error") {
    return (
      <svg viewBox="0 0 16 16" fill="none" aria-hidden="true">
        <path
          d="M8 4.667v4M8 11.333h.007M14 8A6 6 0 1 1 2 8a6 6 0 0 1 12 0Z"
          stroke="currentColor"
          strokeWidth="1.4"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }
  if (kind === "info") {
    return (
      <svg viewBox="0 0 16 16" fill="none" aria-hidden="true">
        <circle cx="8" cy="8" r="6" stroke="currentColor" strokeWidth="1.4" />
        <path d="M8 7.333V11M8 5h.007" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M13.333 4L6 11.333 2.667 8"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

const ICON_COLOR: Record<ToastKind, string> = {
  success: "#00b42a",
  error: "#f53f3f",
  info: "#0080ff",
};

/** 受控 Toast：`open` 展示、`durationMs` 后调 `onClose` 自愈；`key` 变化即重计时。 */
export function Toast({ open, text, kind = "success", durationMs = 2600, onClose }: ToastProps) {
  useEffect(() => {
    if (!open || !onClose) return;
    const timer = window.setTimeout(onClose, durationMs);
    return () => window.clearTimeout(timer);
    // onClose 由调用方内联传入时每渲染都变：只跟 open/text 走，避免反复重计时。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, text, durationMs]);

  if (!open || typeof document === "undefined") return null;
  return createPortal(
    <div className={`kit-toast kit-toast--${kind}`} role="status" aria-live="polite">
      <span className="kit-toast__icon" style={{ color: ICON_COLOR[kind] }} aria-hidden="true">
        <ToastIcon kind={kind} />
      </span>
      <span>{text}</span>
    </div>,
    document.body,
  );
}
