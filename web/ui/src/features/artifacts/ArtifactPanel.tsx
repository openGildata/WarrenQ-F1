import { useEffect, useLayoutEffect, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { buildMediaPathUrl } from "../../shared/lib/mediaUrl";
import { getFileIconSvg } from "../composer/fileIcons";
import { editable, fileName } from "./files";
import { prepareHtml } from "./htmlPreview";
import {
  activate, cancel, changeText, closeTab, edit, hide, reveal, save, useArtifacts, watchActive,
} from "./workspace";
import "./artifacts.css";

const icons = {
  files: "M5 2.5h9L19 8v13.5H5z M14 3v5h5 M8 12h8 M8 16h6",
  down: "m6 9 6 6 6-6",
  folder: "M2 18.5V5a1 1 0 0 1 1-1h6l2 2h9a1 1 0 0 1 1 1v1 M2 19l3-9h17l-3 9H2Z",
  expand: "M4 10V4h6 M14 4h6v6 M20 14v6h-6 M10 20H4v-6",
  restore: "M4 10h6V4 M14 4v6h6 M20 14h-6v6 M10 20v-6H4",
  close: "M5 5l14 14 M19 5 5 19",
  more: "M5 12h.5 M12 12h.5 M19 12h.5",
};

function Icon({ name }: { name: keyof typeof icons }) {
  return <svg width="16" height="16" viewBox="0 0 24 24" aria-hidden="true" fill="none"
    stroke="currentColor" strokeWidth={name === "more" ? 3 : 1.7} strokeLinecap="round" strokeLinejoin="round">
    <path d={icons[name]} />
  </svg>;
}

function FileLabel({ path }: { path: string }) {
  const name = fileName(path);
  return <>
    <span className="artifact-icon" aria-hidden="true" dangerouslySetInnerHTML={{ __html: getFileIconSvg(name) }} />
    <span className="artifact-name">{name}</span>
  </>;
}

function HtmlPreview({ url }: { url: string }) {
  const [page, setPage] = useState<string>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    void fetch(url, { signal: controller.signal, cache: "no-store" }).then((res) => {
      if (!res.ok) throw new Error();
      return res.text();
    }).then(prepareHtml).then((result) => {
      if (!controller.signal.aborted) setPage(result);
    }).catch(() => { if (!controller.signal.aborted) setFailed(true); });
    return () => controller.abort();
  }, [url]);
  if (failed) return <div className="artifact-status">网页读取失败</div>;
  if (page === undefined) return <div className="artifact-status">正在读取网页…</div>;
  return <iframe title="网页预览" sandbox="allow-scripts" referrerPolicy="no-referrer" srcDoc={page}
    allow="camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'; display-capture 'none'" />;
}

function Preview({ path }: { path: string }) {
  const { busy, editing, text, kind } = useArtifacts();
  const [broken, setBroken] = useState(false);
  const [revision] = useState(() => Date.now());
  // 图片和 PDF 由浏览器直接加载，每次打开新版本都要避开旧的媒体缓存。
  const url = buildMediaPathUrl(path) + "&v=" + revision;
  if (kind === "image") return broken ? <div className="artifact-status">图片读取失败</div> :
    <div className="artifact-image"><img alt={fileName(path)} src={url} onError={() => setBroken(true)} /></div>;
  if (kind === "pdf") return <iframe title="PDF 预览" src={url} />;
  if (kind === "html") return <HtmlPreview url={url} />;
  if (kind === "unknown") return <div className="artifact-status">该文件格式暂不支持预览</div>;
  if (editing) return <textarea className="artifact-editor" aria-label="产物内容" value={text}
    readOnly={busy} spellCheck={false} autoFocus onChange={(e) => changeText(e.target.value)} />;
  if (kind === "markdown") return <article className="artifact-markdown">
    <ReactMarkdown remarkPlugins={[remarkGfm]} components={{
      a: ({ href, children }) => href && /^https?:\/\//i.test(href)
        ? <a href={href} target="_blank" rel="noreferrer">{children}</a> : <span>{children}</span>,
      img: ({ alt }) => <span>{alt}</span>,
    }}>{text}</ReactMarkdown>
  </article>;
  return <pre className="artifact-text">{text}</pre>;
}

function FileMenu({ tabs, dismiss }: { tabs: boolean; dismiss: () => void }) {
  const state = useArtifacts();
  const paths = tabs ? state.tabs.map((tab) => tab.path) : state.files;
  return <div className={"artifact-menu" + (tabs ? " artifact-menu--tabs" : "")}>
    {tabs && <div className="artifact-menu-title">打开的标签页
      <button disabled={state.busy} onClick={() => { dismiss(); void closeTab(); }}>全部关闭</button>
    </div>}
    <div className="artifact-menu-list">
      {!paths.length && <div className="artifact-status">暂无产物</div>}
      {paths.map((path) => <div key={path} className="artifact-menu-row" data-active={state.active?.path === path}>
        <button className="artifact-item" title={path} disabled={state.busy} onClick={() => { dismiss(); void activate(path); }}>
          <FileLabel path={path} />
        </button>
        <button className="artifact-action" title={tabs ? "关闭标签页" : "打开所在文件夹"} disabled={state.busy}
          onClick={() => { dismiss(); void (tabs ? closeTab(path) : reveal(path)); }}>
          <Icon name={tabs ? "close" : "folder"} />
        </button>
      </div>)}
    </div>
  </div>;
}

export function ArtifactPanel() {
  const scope = useArtifacts((s) => s.scope);
  return scope ? <Panel key={scope.workspace + "/" + scope.thread} /> : null;
}

function Panel() {
  const state = useArtifacts();
  const { active, busy, ready, editing, dirty, tabs, error, notice, frame } = state;
  const kind = state.kind;
  const officePreview = kind === "office" || kind === "csv";
  const [menu, setMenu] = useState<"files" | "tabs" | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [width, setWidth] = useState(480);
  const [limit, setLimit] = useState(window.innerWidth);
  const [overflow, setOverflow] = useState(false);
  const panel = useRef<HTMLElement>(null);
  const tabList = useRef<HTMLDivElement>(null);
  const dragging = useRef<number | null>(null);
  const [resizing, setResizing] = useState(false);
  const overlay = limit < 280;
  const dismiss = () => setMenu(null);

  // 加载中不重复订阅。重读失败仍要能接收下次覆盖或恢复通知。
  const watched = ready || error ? active : null;
  useEffect(() => {
    if (watched) return watchActive(watched);
  }, [watched]);

  useLayoutEffect(() => {
    const side = panel.current?.parentElement?.querySelector<HTMLElement>(".home-sidebar");
    const measure = () => setLimit(window.innerWidth - (side?.offsetWidth ?? 0) - 484);
    const observer = new ResizeObserver(measure);
    if (side) observer.observe(side);
    observer.observe(document.documentElement);
    measure();
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const list = tabList.current;
    if (!list) { setExpanded(false); return; }
    const measure = () => {
      const available = list.clientWidth + (list.nextElementSibling?.classList.contains("artifact-overflow") ? 32 : 0);
      setOverflow(tabs.length > 1 && tabs.length * 160 > available);
      list.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
    };
    const observer = new ResizeObserver(measure);
    observer.observe(list);
    measure();
    return () => observer.disconnect();
  }, [active, tabs, editing, dirty]);

  useEffect(() => {
    const click = (e: Event) => {
      if (!(e.target instanceof Element) || !e.target.closest(".artifact-popup")) dismiss();
    };
    const keyboard = (e: KeyboardEvent) => {
      if (e.key === "Escape") dismiss();
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s" && useArtifacts.getState().editing) {
        e.preventDefault();
        void save();
      }
    };
    const unload = (e: BeforeUnloadEvent) => {
      if (useArtifacts.getState().editing) { e.preventDefault(); e.returnValue = true; }
    };
    document.addEventListener("pointerdown", click);
    document.addEventListener("keydown", keyboard);
    window.addEventListener("beforeunload", unload);
    return () => {
      document.removeEventListener("pointerdown", click);
      document.removeEventListener("keydown", keyboard);
      window.removeEventListener("beforeunload", unload);
    };
  }, []);

  return <aside className={"artifact-panel" + (expanded || overlay ? " artifact-panel--full" : "")}
    aria-label="产物预览" ref={panel} style={{ width: Math.min(width, Math.max(280, limit)) }}>
    {!expanded && !overlay && <div className="artifact-grip" role="separator" aria-orientation="vertical"
      aria-label="调整产物栏宽度" tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
          e.preventDefault();
          setWidth(Math.max(280, Math.min(limit, Math.min(width, limit) + (e.key === "ArrowLeft" ? 20 : -20))));
        }
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        dragging.current = e.clientX + Math.min(width, limit);
        setResizing(true);
      }}
      onPointerMove={(e) => {
        if (dragging.current !== null) setWidth(Math.max(280, Math.min(limit, dragging.current - e.clientX)));
      }}
      onLostPointerCapture={() => { dragging.current = null; setResizing(false); }} />}
    <div className="artifact-header">
      <div className="artifact-popup" onMouseLeave={dismiss}>
        <button className="artifact-all" aria-expanded={menu === "files"}
          onMouseEnter={() => setMenu("files")} onClick={() => setMenu("files")}>
          <Icon name="files" />全部产物<Icon name="down" />
        </button>
        {menu === "files" && <FileMenu tabs={false} dismiss={dismiss} />}
      </div>
      <div className="artifact-actions">
        {active && <button className="artifact-action" title="打开所在文件夹" disabled={busy}
          onClick={() => void reveal(active.path)}><Icon name="folder" /></button>}
        {!overlay && <button className="artifact-action" title={expanded ? "还原" : "展开"}
          onClick={() => setExpanded(!expanded)}><Icon name={expanded ? "restore" : "expand"} /></button>}
        <button className="artifact-action" title="关闭产物预览" onClick={() => void hide()}><Icon name="close" /></button>
      </div>
    </div>
    {active && <div className="artifact-toolbar">
      <div className="artifact-tabs" role="tablist" ref={tabList} aria-label="打开的标签页">
        {tabs.map(({ path, id }) => <div key={id} data-active={path === active.path} className="artifact-tab">
          <button role="tab" className="artifact-item" aria-selected={path === active.path}
            title={path} disabled={busy} onClick={() => void activate(path)}><FileLabel path={path} /></button>
          <button className="artifact-action" title={"关闭 " + fileName(path)} disabled={busy}
            onClick={() => void closeTab(path)}><Icon name="close" /></button>
        </div>)}
      </div>
      {overflow && <div className="artifact-popup artifact-overflow">
        <button className="artifact-action" title="打开的标签页" aria-expanded={menu === "tabs"}
          onClick={() => setMenu(menu === "tabs" ? null : "tabs")}><Icon name="more" /></button>
        {menu === "tabs" && <FileMenu tabs dismiss={dismiss} />}
      </div>}
      {ready && editable(kind) && <div className="artifact-edit-actions">
        {editing ? <>
          {dirty && <span className="artifact-dirty" title="有修改未保存">有修改未保存</span>}
          <button disabled={busy} onClick={() => void cancel()}>取消</button>
          <button className="artifact-save" disabled={busy} onClick={() => void save()}>保存</button>
        </> : <button className="artifact-edit" disabled={busy} onClick={() => void edit()}>编辑</button>}
      </div>}
    </div>}
    {(error || notice) && <div className={"artifact-notice" + (error ? " is-error" : "")} role={error ? "alert" : "status"}>
      {error || notice}
      {error && active && !ready && !busy && <button onClick={() => void activate(active.path)}>重试</button>}
    </div>}
    <div className="artifact-content" aria-busy={busy}>
      {frame && <iframe title="Office 文档" src={frame} className="artifact-office"
        allow="clipboard-read; clipboard-write" sandbox="allow-scripts allow-same-origin allow-downloads allow-modals"
        referrerPolicy="no-referrer" style={{ visibility: officePreview && ready ? "visible" : "hidden" }} />}
      {!active && <div className="artifact-status">请选择产物</div>}
      {active && ready && !officePreview && <Preview key={active.id} path={active.path} />}
      {busy && !ready && <div className="artifact-status" role="status">正在打开文档…</div>}
      {(resizing || (busy && ready)) && <div className="artifact-shield" />}
    </div>
  </aside>;
}
