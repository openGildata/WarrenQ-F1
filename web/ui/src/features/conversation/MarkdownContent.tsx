import type { Components } from "react-markdown";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { useMemo, useState } from "react";
import { toMediaUrl } from "../../shared/lib/mediaUrl";
import { ImageViewer, type ViewerImageItem } from "./ImageViewer";

export interface MarkdownContentProps {
  text: string;
  streaming?: boolean;
}

function extractLanguage(className?: string): string | null {
  if (!className) return null;
  const m = className.match(/language-([\w-]+)/);
  return m ? m[1] : null;
}

function basenameOfPath(p: string): string {
  const t = (p ?? "").replace(/\\/g, "/");
  const parts = t.split("/");
  return parts[parts.length - 1] || p;
}

/**
 * 相对路径判定（无 scheme 的引用）：模型偶发把产物写成 `[标题](文件名.html)` 这类
 * 相对路径链接，点击会按当前 origin 解析到 web-server 上不存在的路径，命中 SPA
 * fallback 回首页、新标签页又不继承 sessionStorage 登录态而落到登录页。
 * 这类链接一律降级为纯文本不跳转；http(s)/mailto 等外链与协议相对 `//host` 不在此列。
 */
function isRelativeHref(href?: string | null): boolean {
  const h = (href ?? "").trim();
  if (!h) return true;
  if (/^[a-zA-Z]:[\\/]/.test(h) || h.startsWith("\\\\")) return true;
  if (h.startsWith("//")) return false;
  if (/^[a-z][a-z0-9+.-]*:/i.test(h)) return false;
  return true;
}

/** 从 markdown 文本按出现顺序收集图片，供查看器翻页（与 render 侧 `img` 同口径）。 */
function collectMarkdownViewerItems(text: string): ViewerImageItem[] {
  if (!text || !text.includes("![")) return [];
  const re = /!\[[^\]]*\]\(\s*<?([^)\s]+)>?(?:\s+"[^"]*")?\s*\)/g;
  const out: ViewerImageItem[] = [];
  const seen = new Set<string>();
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const raw = (m[1] ?? "").trim();
    if (!raw) continue;
    const mapped = toMediaUrl(raw);
    if (!mapped || seen.has(mapped)) continue;
    seen.add(mapped);
    out.push({ src: mapped, rawPath: raw, name: basenameOfPath(raw) || "图片" });
    if (out.length >= 20) break;
  }
  return out;
}

export function MarkdownContent({ text, streaming }: MarkdownContentProps) {
  const [viewerIndex, setViewerIndex] = useState<number | null>(null);
  // 内容签名防新引用死循环（`04-pitfalls.md [R4D8KQ]`）：只依赖 text。
  const viewerItems = useMemo(() => collectMarkdownViewerItems(text ?? ""), [text]);
  const viewerSignature = useMemo(() => viewerItems.map((v) => v.src).join("|"), [viewerItems]);

  const components: Components = useMemo(
    () => ({
      h1: ({ children }) => <h1 className="md-h1">{children}</h1>,
      h2: ({ children }) => <h2 className="md-h2">{children}</h2>,
      h3: ({ children }) => <h3 className="md-h3">{children}</h3>,
      h4: ({ children }) => <h4 className="md-h4">{children}</h4>,
      p: ({ children }) => <p className="md-p">{children}</p>,
      ul: ({ children }) => <ul className="md-ul">{children}</ul>,
      ol: ({ children }) => <ol className="md-ol">{children}</ol>,
      li: ({ children }) => <li className="md-li">{children}</li>,
      input: ({ checked, type }) => {
        if (type === "checkbox") {
          return <input type="checkbox" checked={checked} readOnly disabled className="md-task-check" />;
        }
        return <input type={type} checked={checked} readOnly disabled />;
      },
      a: ({ children, href }) => {
        if (isRelativeHref(href)) return <span>{children}</span>;
        return (
          <a className="md-link" href={href} target="_blank" rel="noreferrer noopener">
            {children}
          </a>
        );
      },
      blockquote: ({ children }) => <blockquote className="md-quote">{children}</blockquote>,
      hr: () => <hr className="md-hr" />,
      table: ({ children }) => (
        <div className="md-table-wrap">
          <table className="md-table">{children}</table>
        </div>
      ),
      th: ({ children }) => <th className="md-th">{children}</th>,
      td: ({ children }) => <td className="md-td">{children}</td>,
      pre: ({ children }) => <pre className="md-pre">{children}</pre>,
      code: ({ className, children }) => {
        const lang = extractLanguage(className);
        if (lang) {
          return (
            <span className="md-codeblock-head" data-lang={lang}>
              <span className="md-codeblock-lang">{lang}</span>
              <button
                type="button"
                className="md-codeblock-copy"
                title="复制代码"
                aria-label="复制代码"
                onClick={(e) => {
                  const btn = e.currentTarget;
                  const codeEl = btn.parentElement?.querySelector("code");
                  const txt = codeEl?.innerText ?? "";
                  if (!txt) return;
                  void navigator.clipboard?.writeText(txt).then(
                    () => {
                      const old = btn.textContent;
                      btn.textContent = "已复制";
                      window.setTimeout(() => {
                        btn.textContent = old;
                      }, 1500);
                    },
                    () => {},
                  );
                }}
              >
                复制
              </button>
              <code className={`md-codeblock-code language-${lang}`}>{children}</code>
            </span>
          );
        }
        const raw = String(children ?? "");
        const multiline = raw.includes("\n");
        if (multiline) {
          return <code className="md-codeblock-code">{children}</code>;
        }
        return <code className="md-inline-code">{children}</code>;
      },
      strong: ({ children }) => <strong className="md-strong">{children}</strong>,
      em: ({ children }) => <em className="md-em">{children}</em>,
      del: ({ children }) => <del className="md-del">{children}</del>,
      img: ({ src, alt, title }) => {
        const raw = typeof src === "string" ? src : "";
        const mapped = toMediaUrl(raw);
        if (!mapped) return null;
        const idx = viewerItems.findIndex((v) => v.src === mapped);
        return (
          <button
            type="button"
            className="md-img-link md-img-btn"
            onClick={() => setViewerIndex(idx >= 0 ? idx : 0)}
            title={`${typeof alt === "string" && alt ? alt : basenameOfPath(raw)}（点击查看大图）`}
            aria-label={`查看大图 ${typeof alt === "string" ? alt : "图片"}`}
          >
            {/* eslint-disable-next-line @next/next/no-img-element */}
            <img
              className="md-img"
              src={mapped}
              alt={typeof alt === "string" ? alt : ""}
              title={typeof title === "string" ? title : undefined}
              loading="lazy"
            />
          </button>
        );
      },
    }),
    // viewerItems 每次 render 新引用，用签名避免 components 无限重建。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [viewerSignature],
  );

  void viewerItems;
  return (
    <div className="md-content">
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={components}>
        {text}
      </ReactMarkdown>
      {streaming ? <span className="chat-msg__cursor" aria-hidden="true">{"\u258D"}</span> : null}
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
