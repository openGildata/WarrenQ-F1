// home/task 对话气泡（源 `ui/src/ui/chat-claw/grouped-render.ts` + `message.ts` +
// `controls.ts` + `copy-as-markdown.ts` + `speech.ts` 去 lit 化 React 重写）。
// 只迁移三样：数据层行为（时间戳格式/复制/TTS去markdown/删除确认文案）、
// 样式（user蓝泡/assistant透明/footer条）、行为语义（streaming时隐藏footer）。
// 展示层 React 重写，类名与源一致以复用语义。不迁 tool 大折叠，tool 保持现有小卡片。

import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { ChatMsg, SessionImage } from "../../api/items";
import { MONITOR_RESULT_LABELS } from "../../api/items";
import { CopyIcon, VolumeIcon, CheckIcon, ShareIcon } from "../../shared/ui-kit/icons";
import { MarkdownContent } from "./MarkdownContent";
import { RichSegments } from "./RichSegments";
import { parseComposerSegments, stripComposerTags } from "../../shared/lib/composerTags";
import { toMediaUrl } from "../../shared/lib/mediaUrl";
import { ImageViewer, type ViewerImageItem } from "./ImageViewer";

function basenameOfPath(p: string): string {
  const t = (p ?? "").replace(/\\/g, "/");
  const parts = t.split("/");
  return parts[parts.length - 1] || p;
}

function isImageTextDuplicate(text: string, images?: SessionImage[]): boolean {
  if (!text || !images || images.length === 0) return false;
  const t = text.trim();
  if (!t) return false;
  return images.some((img) => (img.src ?? "").trim() !== "" && (img.src ?? "").trim() === t);
}

export function BubbleImages({ images }: { images?: SessionImage[] }) {
  const [viewerIndex, setViewerIndex] = useState<number | null>(null);
  const viewerItems: ViewerImageItem[] = (images ?? [])
    .map((img) => {
      const src = toMediaUrl(img.src);
      if (!src) return null;
      const raw = (img.src ?? "").trim();
      return { src, rawPath: raw, name: basenameOfPath(raw) || img.alt || "图片", alt: img.alt } as ViewerImageItem;
    })
    .filter((v): v is ViewerImageItem => v !== null);
  if (!images || images.length === 0) return null;
  const items = images.slice(0, 6);
  return (
    <div className="chat-bubble-images" aria-label={`图片 ${images.length} 张`}>
      {items.map((img, i) => {
        const src = toMediaUrl(img.src);
        if (!src) return null;
        // 全图列表下标：展示只取前 6，查看器翻页走全量 viewerItems。
        const fullIndex = viewerItems.findIndex((v) => v.src === src);
        return (
          <button
            key={`${src}#${i}`}
            type="button"
            className="chat-bubble-image-link chat-bubble-image-btn"
            onClick={() => setViewerIndex(fullIndex >= 0 ? fullIndex : i)}
            title={`${img.alt || img.src}（点击查看大图）`}
            aria-label={`查看大图 ${img.alt || `图片${i + 1}`}`}
          >
            {/* eslint-disable-next-line @next/next/no-img-element */}
            <img
              className="chat-bubble-image"
              src={src}
              alt={img.alt || `图片${i + 1}`}
              loading="lazy"
            />
          </button>
        );
      })}
      {images.length > items.length && (
        <span className="chat-bubble-images-more">+{images.length - items.length}</span>
      )}
      {viewerIndex !== null && viewerItems[viewerIndex] && (
        <ImageViewer
          items={viewerItems}
          index={viewerIndex}
          onIndexChange={setViewerIndex}
          onClose={() => setViewerIndex(null)}
        />
      )}
    </div>
  );
}

// 源 `grouped-render/timestamp.ts:formatChatTimestamp` 原样：当天 HH:MM，历史 YYYY-MM-DD HH:MM
// （保留给定时任务运行标记等旧口径；气泡 footer 用下面精确到秒的 formatBubbleTimestamp）。
export function formatChatTimestamp(timestamp: number, now: number = Date.now()): string {
  if (!Number.isFinite(timestamp)) return "";
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (v: number) => String(v).padStart(2, "0");
  const year = date.getFullYear();
  const month = pad(date.getMonth() + 1);
  const day = pad(date.getDate());
  const hours = pad(date.getHours());
  const minutes = pad(date.getMinutes());
  const today = new Date(now);
  if (year === today.getFullYear() && date.getMonth() === today.getMonth() && date.getDate() === today.getDate()) {
    return `${hours}:${minutes}`;
  }
  return `${year}-${month}-${day} ${hours}:${minutes}`;
}

/** 气泡 footer 时间：当天 `HH:mm:ss`，跨天 `YYYY-MM-DD HH:mm:ss`（精确到秒）。 */
export function formatBubbleTimestamp(timestamp: number, now: number = Date.now()): string {
  if (!Number.isFinite(timestamp)) return "";
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (v: number) => String(v).padStart(2, "0");
  const ymd = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  const hms = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  const today = new Date(now);
  const sameDay =
    date.getFullYear() === today.getFullYear() &&
    date.getMonth() === today.getMonth() &&
    date.getDate() === today.getDate();
  return sameDay ? hms : `${ymd} ${hms}`;
}

// 从 ChatView 的 key 反解时间（`u:${Date.now()}` / `s:` / `e:` / `t:` / `r:`），
// 历史 `h:` 无时间戳返回 undefined（不编造）。
export function parseTimeFromKey(key: string): number | undefined {
  const m = key.match(/:(\d{10,13})$/);
  if (!m) return undefined;
  const n = Number(m[1]);
  if (!Number.isFinite(n)) return undefined;
  const ms = m[1].length === 10 ? n * 1000 : n;
  return ms > 0 ? ms : undefined;
}

// 源 `speech.ts:stripMarkdown` 原样（TTS 播报去 markdown）。
function stripMarkdown(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, "")
    .replace(/`[^`]+`/g, "")
    .replace(/!\[.*?\]\(.*?\)/g, "")
    .replace(/\[([^\]]+)\]\(.*?\)/g, "$1")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/\*{1,3}(.*?)\*{1,3}/g, "$1")
    .replace(/_{1,3}(.*?)_{1,3}/g, "$1")
    .replace(/^>\s?/gm, "")
    .replace(/^[-*_]{3,}\s*$/gm, "")
    .replace(/^\s*[-*+]\s+/gm, "")
    .replace(/^\s*\d+\.\s+/gm, "")
    .replace(/<[^>]+>/g, "");
}

function isTtsSupported(): boolean {
  return typeof window !== "undefined" && "speechSynthesis" in window && typeof SpeechSynthesisUtterance !== "undefined";
}

export interface MessageBubbleProps {
  m: ChatMsg;
  senderName?: string;
  time?: number;
  /** 定时任务实际触发时间，随本轮结论显示。 */
  runAtMs?: number;
  /** turn 运行中=true：仅保留复制，TTS终态才显示 */
  running?: boolean;
  /** 非最后一条agent=true：连复制一起隐藏，只留名字+时间戳 */
  hideAll?: boolean;
  /** 挂到 `chat-group-footer` 上的额外内容（本轮产物卡片，只传每轮最后一个 agent）。 */
  footerExtra?: ReactNode;
  /** 分享入口：复制旁的分享触发（由 ChatView 注入进分享模式）。 */
  onShare?: () => void;
}

function escapeClipboardHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function escapeClipboardAttr(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/**
 * 用户气泡复制：plain 写纯名（无 `@`、无原标签，粘到别处不再见元数据），
 * html 写 chip 结构（`ql-skill-chip` / `ql-expert-chip` / `ql-file-card` + data 属性），
 * 粘回输入框时 Composer 按 html 还原成块。
 */
function userMessageToClipboardHtml(raw: string): string {
  const segs = parseComposerSegments(raw ?? "");
  if (segs.length === 0) return "";
  return segs
    .map((seg) => {
      if (seg.type === "text") {
        return escapeClipboardHtml(seg.text).replace(/\n/g, "<br>");
      }
      if (seg.type === "skill") {
        const desc =
          typeof seg.meta.description === "string"
            ? (seg.meta.description as string)
            : "";
        const origin =
          typeof seg.meta.originType === "string"
            ? (seg.meta.originType as string)
            : "";
        return (
          `<span class="ql-skill-chip" data-skill-key="${escapeClipboardAttr(seg.key)}" ` +
          `data-name="${escapeClipboardAttr(seg.name)}"` +
          `${desc ? ` data-description="${escapeClipboardAttr(desc)}"` : ""}` +
          `${origin ? ` data-origin-type="${escapeClipboardAttr(origin)}"` : ""}>` +
          `${escapeClipboardHtml(seg.name)}</span>`
        );
      }
      if (seg.type === "expert") {
        const pic =
          seg.pictureUrl ??
          (typeof seg.meta.pictureUrl === "string"
            ? (seg.meta.pictureUrl as string)
            : "") ??
          "";
        return (
          `<span class="ql-expert-chip" data-expert-id="${escapeClipboardAttr(seg.id)}" ` +
          `data-slug="${escapeClipboardAttr(seg.slug)}" ` +
          `data-name="${escapeClipboardAttr(seg.name)}"` +
          `${pic ? ` data-picture-url="${escapeClipboardAttr(pic)}"` : ""}>` +
          `${escapeClipboardHtml(seg.name)}</span>`
        );
      }
      const isDir =
        seg.meta.isDirectory === true ? ` data-is-directory="true"` : "";
      return (
        `<span class="ql-file-card" data-path="${escapeClipboardAttr(seg.path)}" ` +
        `data-name="${escapeClipboardAttr(seg.name)}"${isDir}>` +
        `${escapeClipboardHtml(seg.name || seg.path)}</span>`
      );
    })
    .join("");
}

async function copyUserMessage(raw: string): Promise<void> {
  // plain 永远是纯名：粘到记事本/别处看不到 `[skill .../]` 元数据。
  const plain = stripComposerTags(raw ?? "");
  const html = userMessageToClipboardHtml(raw ?? "");
  try {
    const ClipboardItemCtor = (window as unknown as { ClipboardItem?: typeof ClipboardItem })
      .ClipboardItem;
    if (ClipboardItemCtor && html) {
      const item = new ClipboardItemCtor({
        "text/plain": new Blob([plain], { type: "text/plain" }),
        "text/html": new Blob([html], { type: "text/html" }),
      });
      await navigator.clipboard.write([item]);
      return;
    }
  } catch {
    // ClipboardItem 不可用/无权限：降级为纯名文本，同样不见元数据。
  }
  await navigator.clipboard.writeText(plain);
}

function CopyButton({ text, richUserRaw }: { text: string; richUserRaw?: string }) {
  const [state, setState] = useState<"idle" | "copied" | "error">("idle");
  const timer = useRef<number | null>(null);
  useEffect(() => () => {
    if (timer.current) window.clearTimeout(timer.current);
  }, []);
  const label = state === "copied" ? "已复制" : state === "error" ? "复制失败" : "复制";
  return (
    <button
      className="btn btn--xs chat-copy-btn"
      type="button"
      title={label}
      aria-label={label}
      disabled={state !== "idle" ? false : undefined}
      onClick={() => {
        if (!text && !richUserRaw) {
          setState("error");
          timer.current = window.setTimeout(() => setState("idle"), 2000);
          return;
        }
        const done = () => {
          setState("copied");
          timer.current = window.setTimeout(() => setState("idle"), 1500);
        };
        const fail = () => {
          setState("error");
          timer.current = window.setTimeout(() => setState("idle"), 2000);
        };
        if (richUserRaw !== undefined) {
          void copyUserMessage(richUserRaw).then(done).catch(fail);
          return;
        }
        void navigator.clipboard
          .writeText(text)
          .then(done)
          .catch(fail);
      }}
    >
      <span className="chat-copy-btn__icon" aria-hidden="true">
        {state === "copied" ? <CheckIcon size={16} /> : <CopyIcon size={16} />}
      </span>
      <span className="chat-copy-btn__label">{label}</span>
    </button>
  );
}

function TtsButton({ text }: { text: string }) {
  const [speaking, setSpeaking] = useState(false);
  useEffect(() => {
    if (!isTtsSupported()) return;
    const onEnd = () => setSpeaking(false);
    // speechSynthesis 无全局结束事件，靠 utterance 回调；此处兜底卸载时停止。
    return () => {
      window.speechSynthesis.cancel();
      onEnd();
    };
  }, []);
  if (!isTtsSupported()) return null;
  return (
    <button
      className={`btn btn--xs chat-tts-btn${speaking ? " chat-tts-btn--active" : ""}`}
      type="button"
      title={speaking ? "Stop speaking" : "Read aloud"}
      aria-label={speaking ? "Stop speaking" : "Read aloud"}
      onClick={() => {
        if (window.speechSynthesis.speaking) {
          window.speechSynthesis.cancel();
          setSpeaking(false);
          return;
        }
        const cleaned = stripMarkdown(stripComposerTags(text));
        if (!cleaned.trim()) return;
        const u = new SpeechSynthesisUtterance(cleaned);
        u.rate = 1.0;
        u.pitch = 1.0;
        u.onend = () => setSpeaking(false);
        u.onerror = () => setSpeaking(false);
        window.speechSynthesis.speak(u);
        setSpeaking(true);
      }}
    >
      <VolumeIcon size={16} />
    </button>
  );
}

export function MessageBubble({ m, senderName, time, runAtMs, running, hideAll, footerExtra, onShare }: MessageBubbleProps) {
  const isUser = m.role === "user";
  const who = senderName ?? (isUser ? "我" : "小Q");
  const ts = time ?? m.atMs ?? parseTimeFromKey(m.key);
  const cronTimestamp = runAtMs === undefined ? "" : formatBubbleTimestamp(runAtMs);
  const showFooter = !m.streaming && !running;
  // 非最后agent直接无footer；turnRunning/streaming期间整条footer隐藏，终态才恢复
  const hideActions = !!running;
  const hideAllActions = !!hideAll && !isUser;
  const monitorStatus = m.monitorResult && (
    <div className="chat-monitor-result" data-result={m.monitorResult}>
      {MONITOR_RESULT_LABELS[m.monitorResult]}
    </div>
  );
  if (hideAllActions) {
    const hideDupText =
      (m.kind === "imageView" || m.kind === "imageGeneration") && isImageTextDuplicate(m.text, m.images);
    return (
      <div className="chat-msg chat-msg--agent">
        <div className="chat-group-messages">
          <div className="chat-bubble fade-in">
            {monitorStatus}
            {hideDupText ? null : <MarkdownContent text={m.text} streaming={m.streaming} />}
            {m.kind === "imageView" || m.kind === "imageGeneration" ? (
              <BubbleImages images={m.images} />
            ) : null}
          </div>
        </div>
      </div>
    );
  }

  if (isUser) {
    // 用户泡按元数据渲染块：`[skill ... meta="..."/]` 显示为 skill chip，不再是 `@文本`。
    // 复制写“纯名 plain + chip html”：粘到别处只见纯名不见元数据，
    // 粘回输入框时 Composer 按 html 还原成块；标题/TTS 才走 strip 后的纯名。
    // `data-query-key` 为右侧对话定位锚点（对标源 `data-query-key=${item.key}`，主会话/覆盖层共用）。
    return (
      <div className="chat-msg chat-msg--user" data-query-key={m.key}>
        <div className="chat-group-messages">
          <div className="chat-bubble user-chat-text fade-in">
            <RichSegments raw={m.text} />
            <BubbleImages images={m.images} />
          </div>
          {showFooter && (
            <div className="chat-group-footer">
              <span className="chat-sender-name">{who}</span>
              {ts != null && <span className="chat-group-timestamp">{formatBubbleTimestamp(ts)}</span>}
              <CopyButton text={stripComposerTags(m.text)} richUserRaw={m.text} />
            </div>
          )}
        </div>
      </div>
    );
  }

  const hideImageDupText =
    (m.kind === "imageView" || m.kind === "imageGeneration") && isImageTextDuplicate(m.text, m.images);
  return (
    <div className="chat-msg chat-msg--agent">
      <div className="chat-group-messages">
        <div className="chat-bubble fade-in">
          {monitorStatus}
          {hideImageDupText ? null : <MarkdownContent text={m.text} streaming={m.streaming} />}
          {m.kind === "imageView" || m.kind === "imageGeneration" ? (
            <BubbleImages images={m.images} />
          ) : null}
        </div>
        {footerExtra}
        {showFooter && (
          <div className="chat-group-footer">
            {runAtMs !== undefined && cronTimestamp ? (
              <time
                className="chat-group-timestamp"
                dateTime={new Date(runAtMs).toISOString()}
                title={new Date(runAtMs).toLocaleString("zh-CN", { hour12: false })}
              >
                {cronTimestamp}
              </time>
            ) : ts != null && (
              <span className="chat-group-timestamp">{formatBubbleTimestamp(ts)}</span>
            )}
            <CopyButton text={m.text} />
            {onShare && !hideActions ? (
              <button
                type="button"
                className="btn btn--xs chat-copy-btn"
                title="分享该轮（进入分享模式并预选本轮）"
                aria-label="分享该轮"
                onClick={onShare}
              >
                <span className="chat-copy-btn__icon" aria-hidden="true">
                  <ShareIcon size={16} />
                </span>
                <span className="chat-copy-btn__label">分享</span>
              </button>
            ) : null}
            {!hideActions && (
              <>
                <div className="divider-line" />
                <TtsButton text={m.text} />
              </>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
