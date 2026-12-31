// 这两个函数分别在隔离外框和报告内运行。保持自包含，不引用工作台作用域。
export function mountReport(html: string) {
  const frame = document.createElement("iframe");
  frame.title = "报告内容";
  frame.sandbox.add("allow-scripts");
  frame.referrerPolicy = "no-referrer";
  // 在无工作台权限的外框创建 blob:null 地址，报告的相对锚点只在自己的文档内解析。
  const url = URL.createObjectURL(new Blob([html], { type: "text/html;charset=utf-8" }));
  // 正常加载不依赖跨窗口回执。只在导航被拦截或报告离开当前文档时恢复静态正文。
  function restoreStatic() {
    if (!frame.sandbox.contains("allow-scripts")) return;
    frame.sandbox.remove("allow-scripts");
    frame.src = url;
  }

  document.addEventListener("securitypolicyviolation", (event) => {
    if (event.effectiveDirective === "frame-src" && event.disposition === "enforce") restoreStatic();
  });
  window.addEventListener("message", (event) => {
    // 离开文档后消息来源可能已销毁，用本次预览独有的 Blob 地址核对通知。
    if (event.source !== null && event.source !== frame.contentWindow) return;
    if (event.origin === "null" && event.data === "report-pagehide:" + url) restoreStatic();
  });

  frame.src = url;
  document.body.append(frame);
  window.addEventListener("pagehide", (event) => {
    if (!event.persisted) URL.revokeObjectURL(url);
  });
}

export function reportInteraction(charts: boolean) {
  // 只在双层沙箱的不透明来源中运行普通报告脚本。无法隔离原生接口时保留页内导航。
  function canRunScripts() {
    try {
      if (window.origin !== "null" || window.parent === window.top || location.protocol !== "blob:") return false;
      const host = window as Window & { chrome?: { webview?: unknown }; webkit?: { messageHandlers?: unknown } };
      const desktop = "__TAURI_INTERNALS__" in host || "ipc" in host;
      if (host.webkit?.messageHandlers || (desktop && !host.chrome?.webview)) return false;
      // 创建预览地址由外框负责，报告不能生成新的 Blob 文档替换当前页面。
      Object.defineProperty(URL, "createObjectURL", { value: undefined, configurable: false, writable: false });
      // WebRTC 不受 connect-src 完整约束。禁用独立通信通道及 WebView2 的原生消息接口。
      for (const key of ["RTCPeerConnection", "webkitRTCPeerConnection", "mozRTCPeerConnection"]) {
        if (key in host) Object.defineProperty(host, key, { value: undefined, configurable: false, writable: false });
      }
      // Windows 的 ipc 通过 window.chrome.webview 发送消息。先封住原生通道，网络通道由 CSP 禁止。
      if (host.chrome?.webview) {
        Object.defineProperty(host, "chrome", { value: undefined, writable: false, configurable: false });
      }
      return !host.chrome?.webview;
    } catch {
      return false;
    }
  }

  if (!canRunScripts() && !charts) {
    const policy = document.createElement("meta");
    policy.httpEquiv = "Content-Security-Policy";
    policy.content = "script-src 'none'";
    document.head.append(policy);
  } else if (!charts && typeof IntersectionObserver === "function") {
    // 跨源沙箱会忽略默认视口的 rootMargin。让报告按自己的文档计算可见区域，
    // 既保留原页面的滚动定位规则，也不暴露外层工作台的布局。
    window.IntersectionObserver = class extends IntersectionObserver {
      constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
        super(callback, options?.rootMargin && !options.root ? { ...options, root: document } : options);
      }
    };
  }

  window.addEventListener("click", (event) => {
    if (event.defaultPrevented) return;
    const link = event.composedPath().find((node) => node instanceof Element && node.matches("a, area")) as Element | undefined;
    if (!link) return;
    event.preventDefault();
    const href = link.getAttribute("href") ?? link.getAttribute("xlink:href");
    if (!href?.startsWith("#")) return;
    // 触发 :target 和 hashchange，同时避免工作台后退时逐个经过报告章节。
    location.replace(location.href.split("#")[0] + href);
  });
  // 跳到 about:blank 等地址时可能没有 CSP 违规事件。该通知只允许外框收紧权限。
  const reportUrl = location.href.split("#")[0];
  window.addEventListener("pagehide", (event) => {
    if (!event.persisted) parent.postMessage("report-pagehide:" + reportUrl, "*");
  });
}
