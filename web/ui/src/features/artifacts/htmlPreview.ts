import { mountReport, reportInteraction } from "./htmlInteraction";

// 对应 html-design 的 inline-charts.mjs 实际嵌入的脚本文本，按顺序为
// vendor/echarts.min.js 和 report-charts.js。升级时需重新审核，不能从产物生成白名单。
const chartHashes = [
  "XOWIMiBWBiCWcqpbs3TWWZ7y+mELH4InGGUmDdNf5eo=",
  "h1pZEb6L0Td3B0DaHTQDe9b9d/3n4/0z0Hz9jDSyvHQ=",
];

const policy = "default-src 'none'; connect-src 'none'; worker-src 'none'; object-src 'none'; "
  + "img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'";
const inline = "; script-src 'unsafe-inline'";

function header(csp: string) {
  return '<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="' + csp
    + '"><meta name="referrer" content="no-referrer"><meta http-equiv="x-dns-prefetch-control" content="off">';
}

async function scriptHash(text: string) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return btoa(String.fromCharCode(...new Uint8Array(digest)));
}

async function prepareCharts(doc: Document, bootstrap: string) {
  const config = 'script[type="application/json"][data-report-chart]:not([src])';
  const trusted = new Map<string, string>();
  for (const script of doc.querySelectorAll("script")) {
    if (script.matches(config)) continue;
    script.remove();
    if (!globalThis.crypto?.subtle || trusted.size === chartHashes.length) continue;
    const text = script.textContent ?? "";
    const hash = await scriptHash(text);
    if (chartHashes.includes(hash)) trusted.set(hash, text);
  }
  if (!globalThis.crypto?.subtle) return "; script-src 'none'";
  if (trusted.size === chartHashes.length && doc.querySelector(config)) {
    for (const hash of chartHashes) {
      const script = doc.createElement("script");
      script.textContent = trusted.get(hash)!;
      doc.body.append(script);
    }
  }
  const hashes = [await scriptHash(bootstrap), ...trusted.keys()];
  return "; script-src-attr 'none'; script-src " + hashes.map(h => "'sha256-" + h + "'").join(" ");
}

export async function prepareHtml(html: string): Promise<string> {
  // 用没有浏览上下文的文档处理，报告节点不挂载到工作台。
  const doc = document.implementation.createHTMLDocument("");
  doc.documentElement.innerHTML = html;
  const charts = !!doc.querySelector("script[data-report-chart]");
  for (const node of doc.querySelectorAll("base, meta[http-equiv], iframe, frame, object, embed, link, script[src]")) node.remove();
  for (const link of doc.querySelectorAll("a, area")) {
    for (const attr of ["href", "xlink:href"]) {
      if (!link.getAttribute(attr)?.startsWith("#")) link.removeAttribute(attr);
    }
    for (const attr of ["target", "download", "ping"]) link.removeAttribute(attr);
  }

  const bootstrap = "(" + reportInteraction.toString() + ")(" + charts + ")";
  const scripts = charts ? await prepareCharts(doc, bootstrap) : inline;
  const report = header(policy + "; frame-src 'none'" + scripts)
    + "<script>" + bootstrap + "</script>" + doc.documentElement.outerHTML;

  // 外框只创建无权限的 Blob 子页。报告内容作为转义后的数据传入，不能结束外框的 script。
  // 只有父框的 frame-src 能限制子页通过 location 发起的文档导航。
  const data = JSON.stringify(report).replace(/</g, "\\u003c");
  return header(policy + "; frame-src blob:" + inline)
    + "<style>body{margin:0}iframe{display:block;border:0;width:100vw;height:100vh}</style>"
    + "<body><script>(" + mountReport.toString() + ")(" + data + ")</script>";
}
