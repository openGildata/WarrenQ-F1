// 统一媒体直链拼装（对标 `web/server/src/handlers/media.rs`）。
// 前端 `<img>` 直引同源 `/api/media`，不走 `ws + base64`：
// - `http(s)` 远端图 -> `/api/media?url=<encodeURIComponent>`；
// - 本地绝对路径（工作区内外均可） -> `/api/media?path=<encodeURIComponent>`；
// - `data:/blob:`、` /api/media`、`/group1/*` 原样直出。

/** 已是可直出的同源媒体地址时原样返回。 */
function isPassthrough(src: string): boolean {
  return (
    src.startsWith("/api/media") ||
    src.startsWith("/group1/") ||
    src.startsWith("data:") ||
    src.startsWith("blob:")
  );
}

function isHttpUrl(src: string): boolean {
  return /^https?:\/\//i.test(src);
}

/** `file:///E:/a.png` -> `E:/a.png`，其余原样。 */
function stripFileScheme(src: string): string {
  if (!/^file:\/\//i.test(src)) return src;
  let p = src.replace(/^file:\/\//i, "");
  try {
    p = decodeURIComponent(p);
  } catch {
    // ignore
  }
  // `file:///E:/a.png` -> `/E:/a.png`，去首斜杠还原盘符。
  if (/^\/[a-zA-Z]:[\/\\]/.test(p)) return p.slice(1);
  return p;
}

/** 本地绝对路径判定：盘符 / UNC / POSIX `/` 开头。 */
export function isAbsoluteLocalPath(src: string): boolean {
  const s = stripFileScheme(src.trim());
  if (!s) return false;
  if (/^[a-zA-Z]:[\\/]/.test(s)) return true;
  if (s.startsWith("\\\\")) return true;
  if (s.startsWith("/")) return true;
  return false;
}

/**
 * 还原查看器条目的本地绝对路径（供桌面壳定位用）。
 * 入参可为原始路径（绝对/`file://`）或已拼好的 `/api/media?path=` 地址；
 * 远端 http(s)、`data:`/`blob:`、相对路径一律返回 `""`（无从定位，按钮隐藏）。
 */
export function extractLocalPath(value: string | undefined | null): string {
  if (!value) return "";
  const trimmed = value.trim();
  if (!trimmed) return "";
  if (trimmed.startsWith("/api/media")) {
    try {
      const parsed = new URL(trimmed, "http://localhost");
      const p = parsed.searchParams.get("path")?.trim() ?? "";
      if (!p) return "";
      const noScheme = stripFileScheme(p);
      return isAbsoluteLocalPath(noScheme) ? noScheme : "";
    } catch {
      return "";
    }
  }
  const noScheme = stripFileScheme(trimmed);
  return isAbsoluteLocalPath(noScheme) ? noScheme : "";
}

export function buildMediaPathUrl(path: string): string {
  return `/api/media?path=${encodeURIComponent(path)}`;
}

export function buildMediaRemoteUrl(url: string): string {
  return `/api/media?url=${encodeURIComponent(url)}`;
}

/**
 * 任意图片 `src` 归一为可直出的同源地址。
 * 空 -> `""`；相对路径（非绝对）原样返回，交由浏览器按原语义加载。
 */
export function toMediaUrl(raw: string | undefined | null): string {
  if (!raw) return "";
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (isPassthrough(trimmed)) return trimmed;
  if (isHttpUrl(trimmed)) return buildMediaRemoteUrl(trimmed);
  const noScheme = stripFileScheme(trimmed);
  if (isAbsoluteLocalPath(noScheme)) return buildMediaPathUrl(noScheme);
  return trimmed;
}
