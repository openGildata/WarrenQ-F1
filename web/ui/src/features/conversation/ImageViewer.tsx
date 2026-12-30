// 独立全屏图片查看器（不依赖 shared/ui-kit/Modal，自闭环 portal + 自有样式）。
// 入口：对话气泡直显图（MessageBubble BubbleImages）、markdown 图片（MarkdownContent）、
// 任务产出图片卡（SessionFilesPanel）。浏览器可查看的图片统一进查看器，不跳新签页。
// 仅桌面壳：本地图头栏「打开目录」走 `plugin:opener|reveal_item_in_dir` 定位；浏览器模式不显示。
import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { isDesktopShell } from "../shell/AppHeader";
import { extractLocalPath } from "../../shared/lib/mediaUrl";
import { desktopInvoke } from "../../shared/lib/tauriBridge";
import "./image-viewer.css";

export interface ViewerImageItem {
  /** 已可直出的展示地址（`toMediaUrl` 之后）。 */
  src: string;
  /** 原始路径（仅用于标题提示）。 */
  rawPath?: string;
  /** 头栏展示的文件名。 */
  name?: string;
  alt?: string;
}

export interface ImageViewerProps {
  items: ViewerImageItem[];
  index: number;
  onIndexChange: (i: number) => void;
  onClose: () => void;
}

const MIN_SCALE = 0.2;
const MAX_SCALE = 8;

function clampScale(v: number): number {
  if (!Number.isFinite(v)) return 1;
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, v));
}

export function ImageViewer({ items, index, onIndexChange, onClose }: ImageViewerProps) {
  const safeIndex = items.length === 0 ? 0 : Math.min(Math.max(index, 0), items.length - 1);
  const cur = items[safeIndex];
  // 桌面外壳（Tauri）下头部是拖拽区+窗口控制，查看器需下移避让，保持头部可点。
  const [isDesktop] = useState(() => {
    try {
      return isDesktopShell();
    } catch {
      return false;
    }
  });
  // 桌面壳「打开目录」目标路径：仅本地绝对路径图可定位，远端/相对路径为 ""（按钮隐藏）。
  const revealPath = isDesktop
    ? extractLocalPath(cur?.rawPath) || extractLocalPath(cur?.src)
    : "";
  const [scale, setScale] = useState(1);
  const [rotation, setRotation] = useState(0);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const [actualSize, setActualSize] = useState(false);
  const [naturalSize, setNaturalSize] = useState<{ w: number; h: number } | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [revealState, setRevealState] = useState<"idle" | "opening" | "done" | "error">("idle");
  const dragRef = useRef<{ startX: number; startY: number; origX: number; origY: number; dragging: boolean }>({
    startX: 0,
    startY: 0,
    origX: 0,
    origY: 0,
    dragging: false,
  });
  const pinchRef = useRef<{ dist: number; scale: number } | null>(null);
  const revealTimerRef = useRef<number | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);

  // 切图时重置视图（缩放/旋转/位移/实际尺寸/加载态）。
  useEffect(() => {
    setScale(1);
    setRotation(0);
    setOffset({ x: 0, y: 0 });
    setActualSize(false);
    setNaturalSize(null);
    setLoadError(false);
    setRevealState("idle");
  }, [safeIndex, cur?.src]);

  // 锁 body 滚动 + Esc/方向键/缩放快捷键。
  useEffect(() => {
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        if (safeIndex > 0) onIndexChange(safeIndex - 1);
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        if (safeIndex < items.length - 1) onIndexChange(safeIndex + 1);
      } else if (e.key === "+" || e.key === "=") {
        e.preventDefault();
        setScale((s) => clampScale(s * 1.25));
      } else if (e.key === "-" || e.key === "_") {
        e.preventDefault();
        setScale((s) => clampScale(s / 1.25));
      } else if (e.key === "0") {
        e.preventDefault();
        setScale(1);
        setOffset({ x: 0, y: 0 });
        setActualSize(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      document.body.style.overflow = prevOverflow;
      window.removeEventListener("keydown", onKey);
    };
  }, [items.length, safeIndex, onClose, onIndexChange]);

  const zoomIn = useCallback(() => setScale((s) => clampScale(s * 1.25)), []);
  const zoomOut = useCallback(() => setScale((s) => clampScale(s / 1.25)), []);
  const fitToScreen = useCallback(() => {
    setScale(1);
    setOffset({ x: 0, y: 0 });
    setActualSize(false);
  }, []);
  const showActualSize = useCallback(() => {
    setActualSize(true);
    setScale(1);
    setOffset({ x: 0, y: 0 });
  }, []);
  const rotateLeft = useCallback(() => setRotation((r) => (r - 90 + 360) % 360), []);
  const rotateRight = useCallback(() => setRotation((r) => (r + 90) % 360), []);
  const prev = useCallback(() => {
    if (safeIndex > 0) onIndexChange(safeIndex - 1);
  }, [safeIndex, onIndexChange]);
  const next = useCallback(() => {
    if (safeIndex < items.length - 1) onIndexChange(safeIndex + 1);
  }, [safeIndex, items.length, onIndexChange]);

  // 桌面壳：在系统文件管理器中打开所在目录并定位当前图片（`opener:default` 已含 reveal 权限）。
  const scheduleRevealReset = useCallback(() => {
    if (revealTimerRef.current) window.clearTimeout(revealTimerRef.current);
    revealTimerRef.current = window.setTimeout(() => setRevealState("idle"), 2000);
  }, []);

  const onRevealInDir = useCallback(async () => {
    if (!revealPath || revealState === "opening") return;
    const invoke = desktopInvoke();
    if (!invoke) {
      setRevealState("error");
      scheduleRevealReset();
      return;
    }
    setRevealState("opening");
    try {
      await invoke("plugin:opener|reveal_item_in_dir", { paths: [revealPath] });
      setRevealState("done");
    } catch {
      setRevealState("error");
    }
    scheduleRevealReset();
  }, [revealPath, revealState, scheduleRevealReset]);

  useEffect(
    () => () => {
      if (revealTimerRef.current) window.clearTimeout(revealTimerRef.current);
    },
    [],
  );

  const onWheel = useCallback((e: React.WheelEvent) => {
    e.preventDefault();
    const delta = e.deltaY < 0 ? 1.15 : 1 / 1.15;
    setScale((s) => clampScale(s * delta));
  }, []);

  const onDoubleClick = useCallback(() => {
    setScale((s) => (s < 1.5 ? clampScale(2.5) : 1));
  }, []);

  const onMouseDown = useCallback(
    (e: React.MouseEvent) => {
      // 左键拖拽平移。
      if (e.button !== 0) return;
      dragRef.current = {
        startX: e.clientX,
        startY: e.clientY,
        origX: offset.x,
        origY: offset.y,
        dragging: true,
      };
      e.preventDefault();
    },
    [offset],
  );

  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      const d = dragRef.current;
      if (!d.dragging) return;
      setOffset({ x: d.origX + (e.clientX - d.startX), y: d.origY + (e.clientY - d.startY) });
    };
    const onUp = () => {
      dragRef.current.dragging = false;
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, []);

  const onTouchStart = useCallback(
    (e: React.TouchEvent) => {
      if (e.touches.length === 1) {
        const t = e.touches[0];
        dragRef.current = {
          startX: t.clientX,
          startY: t.clientY,
          origX: offset.x,
          origY: offset.y,
          dragging: true,
        };
      } else if (e.touches.length === 2) {
        dragRef.current.dragging = false;
        const a = e.touches[0];
        const b = e.touches[1];
        const dist = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
        pinchRef.current = { dist, scale };
      }
    },
    [offset, scale],
  );
  const onTouchMove = useCallback((e: React.TouchEvent) => {
    if (e.touches.length === 1 && dragRef.current.dragging) {
      const t = e.touches[0];
      setOffset({
        x: dragRef.current.origX + (t.clientX - dragRef.current.startX),
        y: dragRef.current.origY + (t.clientY - dragRef.current.startY),
      });
    } else if (e.touches.length === 2 && pinchRef.current) {
      const a = e.touches[0];
      const b = e.touches[1];
      const dist = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
      if (dist > 0 && pinchRef.current.dist > 0) {
        const ratio = dist / pinchRef.current.dist;
        setScale(() => clampScale(pinchRef.current!.scale * ratio));
      }
    }
  }, []);
  const onTouchEnd = useCallback(() => {
    dragRef.current.dragging = false;
    pinchRef.current = null;
  }, []);

  if (!cur) return null;
  const raw = (cur.rawPath ?? "").trim();
  const titleName = (cur.name ?? "").trim() || cur.alt?.trim() || `图片 ${safeIndex + 1}`;
  const pct = Math.round(scale * 100);

  const node = (
    <div className={`imgv-overlay${isDesktop ? " imgv-overlay--desktop" : ""}`} role="dialog" aria-modal="true" aria-label={titleName} onClick={onClose}>
      <div className="imgv-shell" onClick={(e) => e.stopPropagation()}>
        <div className="imgv-header">
          <div className="imgv-title" title={raw || cur.src}>
            <span className="imgv-filename">{titleName}</span>
            {items.length > 1 && (
              <span className="imgv-count">
                {safeIndex + 1} / {items.length}
              </span>
            )}
            {naturalSize && (
              <span className="imgv-meta">
                {naturalSize.w}×{naturalSize.h}
              </span>
            )}
          </div>
          <div className="imgv-header-actions" role="toolbar" aria-label="图片操作">
            <div className="imgv-group">
              <button type="button" className="imgv-btn" onClick={zoomOut} title="缩小（-）" aria-label="缩小">
                －
              </button>
              <span className="imgv-pct" title="当前缩放">
                {pct}%
              </span>
              <button type="button" className="imgv-btn" onClick={zoomIn} title="放大（+）" aria-label="放大">
                ＋
              </button>
              <button type="button" className="imgv-btn imgv-btn--text" onClick={fitToScreen} title="适应窗口（0）">
                适应
              </button>
              <button type="button" className="imgv-btn imgv-btn--text" onClick={showActualSize} title="按原始像素显示">
                1:1
              </button>
            </div>
            <div className="imgv-group">
              <button type="button" className="imgv-btn imgv-btn--text" onClick={rotateLeft} title="逆时针旋转90°">
                左转
              </button>
              <button type="button" className="imgv-btn imgv-btn--text" onClick={rotateRight} title="顺时针旋转90°">
                右转
              </button>
            </div>
            {revealPath && (
              <button
                type="button"
                className="imgv-btn imgv-btn--text"
                onClick={() => void onRevealInDir()}
                disabled={revealState === "opening"}
                title={
                  revealState === "error"
                    ? `打开失败：${revealPath}`
                    : `在系统文件管理器中打开所在目录并定位（${revealPath}）`
                }
                aria-label="打开所在目录"
              >
                {revealState === "opening"
                  ? "打开中…"
                  : revealState === "done"
                    ? "已打开"
                    : revealState === "error"
                      ? "打开失败"
                      : "打开目录"}
              </button>
            )}
            <a className="imgv-btn imgv-btn--text imgv-link" href={cur.src} download={titleName} title="下载原图">
              下载
            </a>
            <button type="button" className="imgv-close" onClick={onClose} aria-label="关闭">
              ✕
            </button>
          </div>
        </div>
        <div
          ref={stageRef}
          className={`imgv-stage${actualSize ? " imgv-stage--actual" : ""}`}
          onWheel={onWheel}
          onMouseDown={onMouseDown}
          onTouchStart={onTouchStart}
          onTouchMove={onTouchMove}
          onTouchEnd={onTouchEnd}
        >
          {items.length > 1 && (
            <button
              type="button"
              className="imgv-nav imgv-nav--prev"
              onClick={prev}
              disabled={safeIndex <= 0}
              aria-label="上一张"
              title="上一张（←）"
            >
              ‹
            </button>
          )}
          <div className="imgv-canvas" onDoubleClick={onDoubleClick} title="双击切换缩放">
            {loadError ? (
              <div className="imgv-error">图片加载失败，可尝试新标签页打开</div>
            ) : (
              <img
                key={cur.src}
                className="imgv-img"
                src={cur.src}
                alt={cur.alt || titleName}
                draggable={false}
                onLoad={(e) => {
                  const el = e.currentTarget;
                  if (el.naturalWidth > 0) setNaturalSize({ w: el.naturalWidth, h: el.naturalHeight });
                }}
                onError={() => setLoadError(true)}
                style={{
                  transform: `translate(${offset.x}px, ${offset.y}px) rotate(${rotation}deg) scale(${scale})`,
                  maxWidth: actualSize ? "none" : undefined,
                  maxHeight: actualSize ? "none" : undefined,
                }}
              />
            )}
          </div>
          {items.length > 1 && (
            <button
              type="button"
              className="imgv-nav imgv-nav--next"
              onClick={next}
              disabled={safeIndex >= items.length - 1}
              aria-label="下一张"
              title="下一张（→）"
            >
              ›
            </button>
          )}
        </div>
        {items.length > 1 && (
          <div className="imgv-thumbs" role="listbox" aria-label="图片列表">
            {items.map((it, i) => (
              <button
                key={`${it.src}#${i}`}
                type="button"
                role="option"
                aria-selected={i === safeIndex}
                className={`imgv-thumb${i === safeIndex ? " imgv-thumb--active" : ""}`}
                onClick={() => onIndexChange(i)}
                title={it.name || it.alt || `图片${i + 1}`}
              >
                <img src={it.src} alt={it.alt || it.name || `图片${i + 1}`} loading="lazy" draggable={false} />
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
  return createPortal(node, document.body);
}
