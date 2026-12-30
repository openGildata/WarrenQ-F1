// 这两个函数分别在隔离外框和报告内运行。保持自包含，不引用工作台作用域。
export function mountReport(html: string) {
  const frame = document.createElement("iframe");
  frame.title = "报告内容";
  frame.sandbox.add("allow-scripts");
  frame.referrerPolicy = "no-referrer";
  // 在无工作台权限的外框创建 blob:null 地址，报告的相对锚点只在自己的文档内解析。
  const url = URL.createObjectURL(new Blob([html], { type: "text/html;charset=utf-8" }));
  let ready = false;
  let loaded = false;
  window.addEventListener("message", (event) => {
    if (event.source === frame.contentWindow && event.data === "report-ready") ready = true;
  });
  // 报告主动导航时，外框的 frame-src 会阻止请求。恢复静态正文，避免留下错误页。
  frame.onload = () => {
    const replaced = loaded;
    loaded = true;
    window.setTimeout(() => {
      if (!replaced && ready) return;
      frame.onload = null;
      frame.sandbox.remove("allow-scripts");
      frame.src = url;
    }, 150);
  };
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
  window.addEventListener("DOMContentLoaded", () => parent.postMessage("report-ready", "*"), { once: true });
}
