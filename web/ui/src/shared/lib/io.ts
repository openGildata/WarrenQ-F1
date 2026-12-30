// 通用 HTTP io 服务：浏览器只连同源 `/api/*`（`web/server` 单一入口纯转发）。
//
// - 域名走构建时 env：`VITE_API_BASE`（缺省 `""` = 同源，经 server 转发；
//   跨域直连调试时填网关地址，构建按 `--mode` 注入 `.env.production` 等，见 `.env.example`）。
// - token 由正式登录签发（显式 token，sessionStorage 会话级；同标签页 F5 保留，关页/新开即丢）；未登录不带头，由
//   server 内存会话兜底注入；调用方可显式传入 `token` 覆盖。
// - 正式登录经 `setExplicitToken` 设置显式 token（sessionStorage 会话级）。
// - 超时默认 10s（`VITE_API_TIMEOUT_MS` 可覆盖）。

export type TokenProvider = () => Promise<string | undefined>;

export interface ApiConfig {
  /** 同源时留空；跨域直连调试填网关地址（构建时注入）。 */
  baseUrl: string;
  /** 默认显式 token；登录等无会话场景传 `null` 关闭自动注入。 */
  getToken: TokenProvider | null;
  /** 默认超时毫秒。 */
  timeoutMs: number;
  /** 技能图标等文件资源基址（`VITE_ASSET_BASE`，构建时注入）；留空则相对路径原样返回。 */
  assetBase: string;
}

function envBaseUrl(): string {
  const raw = import.meta.env.VITE_API_BASE ?? "";
  return raw.replace(/\/+$/, "");
}

function envAssetBase(): string {
  const raw = import.meta.env.VITE_ASSET_BASE ?? "";
  return raw.replace(/\/+$/, "");
}

function envTimeoutMs(): number {
  const raw = Number(import.meta.env.VITE_API_TIMEOUT_MS);
  return Number.isFinite(raw) && raw > 0 ? Math.floor(raw) : 10_000;
}

const config: ApiConfig = {
  baseUrl: envBaseUrl(),
  getToken: null,
  timeoutMs: envTimeoutMs(),
  assetBase: envAssetBase(),
};

/** 显式 token 会话键（sessionStorage 会话级：同标签页 F5 保留，关页/新开即丢，新开应用必走登录）。 */
const EXPLICIT_TOKEN_STORAGE_KEY = "xiaoq.web.loginToken";
/** 历史测试键（仅会话内迁移，不再从 localStorage 恢复长效）。 */
const LEGACY_TOKEN_STORAGE_KEY = "xiaoq.web.testLoginToken";
/** 旧品牌兼容（只清理不用）：codex 残留删掉，避免老版本长效 token 复活免登。 */
const LEGACY_CODEX_TOKEN_KEY = "codex.web.loginToken";
const LEGACY_CODEX_TEST_TOKEN_KEY = "codex.web.testLoginToken";

/** 删掉老版本 localStorage 长效 token，强制会话级登录（升级后旧 token 也不复活）。 */
function clearLegacyLocalTokens(): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.removeItem(EXPLICIT_TOKEN_STORAGE_KEY);
    window.localStorage.removeItem(LEGACY_TOKEN_STORAGE_KEY);
    window.localStorage.removeItem(LEGACY_CODEX_TOKEN_KEY);
    window.localStorage.removeItem(LEGACY_CODEX_TEST_TOKEN_KEY);
  } catch {
    // ignore
  }
}

function readPersistedToken(): string | null {
  if (typeof window === "undefined") return null;
  try {
    clearLegacyLocalTokens();
    const cur = window.sessionStorage.getItem(EXPLICIT_TOKEN_STORAGE_KEY);
    if (cur) return cur;
    const legacySession = window.sessionStorage.getItem(LEGACY_TOKEN_STORAGE_KEY);
    if (legacySession) {
      // 一次性迁移到会话主鍵，随关页丢弃。
      try {
        window.sessionStorage.setItem(EXPLICIT_TOKEN_STORAGE_KEY, legacySession);
        window.sessionStorage.removeItem(LEGACY_TOKEN_STORAGE_KEY);
      } catch {
        // ignore
      }
      return legacySession;
    }
    // 旧品牌 codex 残留仅会话内迁移。
    const codexCur = window.sessionStorage.getItem(LEGACY_CODEX_TEST_TOKEN_KEY);
    if (codexCur) {
      try {
        window.sessionStorage.setItem(EXPLICIT_TOKEN_STORAGE_KEY, codexCur);
        window.sessionStorage.removeItem(LEGACY_CODEX_TEST_TOKEN_KEY);
      } catch {
        // ignore
      }
      return codexCur;
    }
    try {
      const codexSession = window.sessionStorage.getItem(LEGACY_CODEX_TOKEN_KEY);
      if (codexSession) {
        window.sessionStorage.setItem(EXPLICIT_TOKEN_STORAGE_KEY, codexSession);
        window.sessionStorage.removeItem(LEGACY_CODEX_TOKEN_KEY);
        return codexSession;
      }
    } catch {
      // ignore
    }
    return null;
  } catch {
    // 隐私模式/禁用存储时退化为纯内存。
    return null;
  }
}

function persistToken(token: string | null): void {
  if (typeof window === "undefined") return;
  try {
    if (token) {
      window.sessionStorage.setItem(EXPLICIT_TOKEN_STORAGE_KEY, token);
      // 同步清掉可能残留的长效键，避免降级回免登。
      clearLegacyLocalTokens();
      window.sessionStorage.removeItem(LEGACY_TOKEN_STORAGE_KEY);
      window.sessionStorage.removeItem(LEGACY_CODEX_TOKEN_KEY);
      window.sessionStorage.removeItem(LEGACY_CODEX_TEST_TOKEN_KEY);
    } else {
      window.sessionStorage.removeItem(EXPLICIT_TOKEN_STORAGE_KEY);
      window.sessionStorage.removeItem(LEGACY_TOKEN_STORAGE_KEY);
      window.sessionStorage.removeItem(LEGACY_CODEX_TOKEN_KEY);
      window.sessionStorage.removeItem(LEGACY_CODEX_TEST_TOKEN_KEY);
      clearLegacyLocalTokens();
    }
  } catch {
    // best-effort：写失败不影响本次会话使用。
  }
}

/** 显式 token（login 签发）：非空时注入 Authorization，供页面内订阅刷新用。 */
const persistedToken = readPersistedToken();
let explicitToken: string | null = persistedToken;
if (persistedToken) config.getToken = () => Promise.resolve(persistedToken);
const explicitTokenListeners = new Set<(token: string | null) => void>();

/** 设置/清除显式 token，并通知已订阅的页面（如技能列表在登录后自动重拉）。 */
export function setExplicitToken(token: string | null): void {
  explicitToken = token;
  config.getToken = token ? () => Promise.resolve(token) : null;
  persistToken(token);
  for (const listener of explicitTokenListeners) listener(token);
}

/** 当前显式 token（未注入时为 null）。 */
export function getExplicitToken(): string | null {
  return explicitToken;
}

/** 订阅显式 token 变化；返回取消订阅函数。 */
export function subscribeExplicitToken(
  listener: (token: string | null) => void,
): () => void {
  explicitTokenListeners.add(listener);
  return () => {
    explicitTokenListeners.delete(listener);
  };
}

/** 由 App 统一处理 HTTP 与对话流报告的登录失效。 */
let unauthorizedHandler: (() => void) | null = null;

export function setUnauthorizedHandler(handler: (() => void) | null): void {
  unauthorizedHandler = handler;
}

/**
 * 由**非 HTTP 通道**触发的会话失效（如 app-server 推送的
 * `turn/error.codexErrorInfo = "unauthorized"`）。
 *
 * 聊天请求由 Rust 侧直连网关发出，401 不会经过这里；但登出动作必须只有一份真相源，
 * 所以直接复用 `notifyUnauthorized()`（即 `App.tsx` 注册的 `unauthorizedHandler`，
 * 含聊天中“登录失效”确认框口径），不另写一套登出逻辑。
 */
export function notifySessionExpired(): void {
  notifyUnauthorized();
}

function isLoginOrLogoutRequest(path: string): boolean {
  // 登录/登出接口自身的 401 是账号密码错或主动登出，不触发全局劫持（避免死循环）。
  return path === "/api/gildata/login" || path === "/api/gildata/login/sms-code"
    || path === "/api/upstream/oauthroot/logout"
    || path.includes("/oauth/v2/oauth/login") || path.includes("/oauth/login");
}

export function notifyUnauthorized(sessionToken = getExplicitToken()): void {
  const handler = unauthorizedHandler;
  if (!handler) return;
  // 忽略上一轮登录会话或旧回调迟到的失效通知。
  void Promise.resolve().then(() => {
    if (sessionToken === getExplicitToken() && handler === unauthorizedHandler) {
      handler();
    }
  }).catch(() => undefined);
}

/** 覆盖默认配置（baseUrl/getToken/timeoutMs/assetBase 按需单项覆盖）。 */
export function configureApi(partial: Partial<ApiConfig>): void {
  if (partial.baseUrl !== undefined) config.baseUrl = partial.baseUrl.replace(/\/+$/, "");
  if (partial.getToken !== undefined) config.getToken = partial.getToken;
  if (partial.timeoutMs !== undefined && partial.timeoutMs > 0) {
    config.timeoutMs = Math.floor(partial.timeoutMs);
  }
  if (partial.assetBase !== undefined) config.assetBase = partial.assetBase.replace(/\/+$/, "");
}

export class ApiError extends Error {
  status: number;
  body: unknown;
  constructor(status: number, body: unknown, path: string) {
    // 后端错误统一为 {error: "具体原因"}，把原文带进 message：
    // 只显示状态码会让弹窗类调用方（只读 e.message）无从排障（如发码 502 看不见是未配置还是认证失败）。
    const detail =
      typeof body === "object" && body !== null && "error" in body && typeof (body as { error: unknown }).error === "string"
        ? (body as { error: string }).error
        : typeof body === "string" && body.trim()
          ? body
          : "";
    super(detail ? `api ${status} ${path}: ${detail}` : `api ${status} ${path}`);
    this.name = "ApiError";
    this.status = status;
    this.body = body;
  }
}

export interface RequestOptions {
  /** 显式 token；传 `null` 本次不带 token（由 server 内存会话兜底）。 */
  token?: string | null;
  /** token 前缀（如 `"Bearer "`）；默认空，源口径原样透传。 */
  tokenPrefix?: string;
  /** 超时毫秒（覆盖默认）。 */
  timeoutMs?: number;
  /** 额外请求头。 */
  headers?: Record<string, string>;
  /** fetch signal（外部取消时与超时二选一，外传优先）。 */
  signal?: AbortSignal;
}

/** 拼 query（跳过 undefined/null）。 */
export function withQuery(
  path: string,
  query?: Record<string, string | number | boolean | undefined | null>,
): string {
  if (!query) return path;
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v !== undefined && v !== null) params.set(k, String(v));
  }
  const qs = params.toString();
  return qs ? `${path}?${qs}` : path;
}

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !(v instanceof FormData) && !(v instanceof Blob);
}

function toAbsolute(path: string): string {
  if (/^https?:\/\//i.test(path)) return path;
  const p = path.startsWith("/") ? path : `/${path}`;
  return `${config.baseUrl}${p}`;
}

/**
 * 文件资源地址归一（对标源 `gildata-url.ts:resolveIconUrl`）：
 * 空 → `""`；已是 http(s) → 原样；相对路径 → 拼 `assetBase`（`VITE_ASSET_BASE`，
 * 构建时注入；未配则原样返回，避免渲染出 `undefined`）。
 */
export function resolveAssetUrl(raw: string | undefined | null): string {
  if (!raw) return "";
  if (/^https?:\/\//i.test(raw)) return raw;
  if (!config.assetBase) return raw;
  return `${config.assetBase}${raw.startsWith("/") ? "" : "/"}${raw}`;
}

/** 底层 fetch：方法/头/body 透传，token 自动注入，非 2xx 抛 `ApiError`。 */
export async function apiFetch(path: string, init: RequestInit, opts: RequestOptions = {}): Promise<Response> {
  const url = toAbsolute(path);
  const sessionToken = getExplicitToken();
  const timeoutMs = opts.timeoutMs ?? config.timeoutMs;
  const controller = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs);
  try {
    // 头名统一小写合并：`opts.headers` 与 `init.headers` 常来自同一对象
    //（如 entities/auth 的 `Authorization`），按原样合并会同时留下
    // `Authorization` 和 `authorization`，fetch 会拼成逗号串发给上游，
    // WarrenQ 会判定为“错误的客户端”。
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries(opts.headers ?? {})) {
      headers[k.toLowerCase()] = v;
    }
    if (init.headers) {
      for (const [k, v] of Object.entries(init.headers as Record<string, string>)) {
        headers[k.toLowerCase()] = v;
      }
    }
    if (opts.token !== null) {
      const token =
        opts.token !== undefined ? opts.token : await config.getToken?.().catch(() => undefined);
      if (token) headers["authorization"] = `${opts.tokenPrefix ?? ""}${token}`;
    }
    const res = await fetch(url, {
      ...init,
      headers,
      signal: opts.signal ?? controller.signal,
    });
    if (!res.ok) {
      const body = await res
        .json()
        .catch(() => null);
      if (res.status === 401 && !isLoginOrLogoutRequest(path)) {
        notifyUnauthorized(sessionToken);
      }
      throw new ApiError(res.status, body, path);
    }
    return res;
  } catch (e) {
    // 超时（自建 timer 触发）包装成人话；外部取消则原样抛出。
    if (timedOut) {
      throw new ApiError(0, { error: "timeout", timeoutMs }, `请求超时（${timeoutMs}ms）：${path}`);
    }
    throw e;
  } finally {
    clearTimeout(timer);
  }
}

/** JSON 请求：body 为普通对象时自动 `JSON.stringify` 并补 `content-type`。 */
export async function requestJson<T>(
  method: string,
  path: string,
  body?: unknown,
  opts: RequestOptions = {},
): Promise<T> {
  const headers: Record<string, string> = { accept: "application/json", ...(opts.headers ?? {}) };
  let payload: BodyInit | undefined;
  if (body !== undefined) {
    if (isPlainObject(body)) {
      headers["content-type"] = headers["content-type"] ?? "application/json";
      payload = JSON.stringify(body);
    } else {
      payload = body as BodyInit;
    }
  }
  const res = await apiFetch(path, { method, headers, body: payload }, opts);
  if (res.status === 204) return undefined as T;
  const text = await res.text();
  if (!text) return undefined as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    throw new ApiError(res.status, text, path);
  }
}

/** 二进制下载（技能包 zip / SKILL.md），返回 Blob 由调用方落盘。 */
export async function downloadBlob(
  method: string,
  path: string,
  body?: unknown,
  opts: RequestOptions = {},
): Promise<Blob> {
  const headers: Record<string, string> = { ...(opts.headers ?? {}) };
  let payload: BodyInit | undefined;
  if (body !== undefined) {
    if (isPlainObject(body)) {
      headers["content-type"] = headers["content-type"] ?? "application/json";
      payload = JSON.stringify(body);
    } else {
      payload = body as BodyInit;
    }
  }
  const res = await apiFetch(path, { method, headers, body: payload }, opts);
  return res.blob();
}
