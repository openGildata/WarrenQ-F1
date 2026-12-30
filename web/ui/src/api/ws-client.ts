// Minimal JSON-RPC over WebSocket client for 小Q app-server.
// Line shape (NOT strict JSON-RPC 2.0, no "jsonrpc" field):
//   C->S { id, method, params? }   S->C { id, result } | { id, error } | { method, params }
// Methods used: initialize/initialized, thread/list, thread/start, turn/start, turn/interrupt.
// Ref: docs/research-frontend/02 + 03.

export type RpcId = string | number;

interface Pending {
  resolve: (v: unknown) => void;
  reject: (e: Error) => void;
  timer?: ReturnType<typeof setTimeout>;
}

interface ThreadListResult {
  data: unknown[];
  readStates?: unknown;
}

export interface ServerRequestMsg {
  id: RpcId;
  method: string;
  params?: unknown;
}

export class XiaoQWsClient {
  private ws: WebSocket | null = null;
  private nextId = 1;
  private pending = new Map<RpcId, Pending>();
  private listeners = new Set<(msg: { method: string; params?: unknown }) => void>();
  private requestListeners = new Set<(req: ServerRequestMsg) => void>();
  private connecting: Promise<void> | null = null;
  /** 当前连接是否已完成 `initialize` 握手（连接维度，`onopen` 复位 false）。 */
  private initialized = false;
  private handshakeCount = 0;
  /** 进行中的握手；并发调用复用同一 promise，避免重复 `initialize`。 */
  private initializing: Promise<void> | null = null;
  url: string;

  constructor(url: string) {
    this.url = url;
  }

  get connected(): boolean {
    return this.ws?.readyState === WebSocket.OPEN;
  }

  onNotification(fn: (msg: { method: string; params?: unknown }) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** Server->client requests (approvals). Respond via {@link respondToServer}. */
  onServerRequest(fn: (req: ServerRequestMsg) => void): () => void {
    this.requestListeners.add(fn);
    return () => this.requestListeners.delete(fn);
  }

  /** Answer a server request: wire shape is `{id, result}` (rpc.rs).
   * Returns false when the socket is not open (caller must keep the modal). */
  respondToServer(id: RpcId, result: unknown): boolean {
    if (!this.connected || !this.ws) return false;
    try {
      this.ws.send(JSON.stringify({ id, result }));
      return true;
    } catch {
      return false;
    }
  }

  respondToServerError(id: RpcId, code: number, message: string): boolean {
    if (!this.connected || !this.ws) return false;
    try {
      this.ws.send(JSON.stringify({ id, error: { code, message } }));
      return true;
    } catch {
      return false;
    }
  }

  connect(): Promise<void> {
    if (this.connected) return Promise.resolve();
    if (this.connecting) return this.connecting;
    this.connecting = new Promise<void>((resolve, reject) => {
      const ws = new WebSocket(this.url);
      const timer = setTimeout(() => {
        try {
          ws.close();
        } catch {
          /* ignore */
        }
        reject(new Error(`ws connect timeout: ${this.url}`));
      }, 8000);
      ws.onopen = () => {
        clearTimeout(timer);
        this.ws = ws;
        // 新连接必须重新握手：清掉上一条连接的握手态。
        this.initialized = false;
        this.initializing = null;
        this.attach(ws);
        resolve();
      };
      ws.onerror = () => {
        clearTimeout(timer);
        reject(new Error(`ws connect failed: ${this.url}`));
      };
    }).finally(() => {
      this.connecting = null;
    });
    return this.connecting;
  }

  private attach(ws: WebSocket) {
    ws.onmessage = (ev) => {
      let msg: Record<string, unknown>;
      try {
        msg = JSON.parse(String(ev.data));
      } catch {
        return;
      }
      if ("id" in msg && ("result" in msg || "error" in msg)) {
        const p = this.pending.get(msg.id as RpcId);
        if (!p) return;
        this.pending.delete(msg.id as RpcId);
        if (p.timer !== undefined) clearTimeout(p.timer);
        if ("error" in msg) {
          const e = msg.error as { code?: number; message?: string };
          p.reject(new Error(`rpc ${e.code ?? "?"}: ${e.message ?? "error"}`));
        } else {
          p.resolve(msg.result);
        }
        return;
      }
      if ("method" in msg && !("id" in msg)) {
        const n = { method: String(msg.method), params: msg.params };
        for (const fn of this.listeners) fn(n);
        return;
      }
      // Server->client requests (approvals etc.): {id, method, params}.
      // Route to approval handlers; the modal must answer via respondToServer.
      if ("id" in msg && "method" in msg) {
        const req: ServerRequestMsg = {
          id: msg.id as RpcId,
          method: String(msg.method),
          params: msg.params,
        };
        for (const fn of this.requestListeners) fn(req);
        return;
      }
    };
    ws.onclose = () => {
      this.ws = null;
      // 断线后握手态失效：重连必须重新 initialize。
      this.initialized = false;
      this.initializing = null;
      for (const [, p] of this.pending) {
        if (p.timer !== undefined) clearTimeout(p.timer);
        p.reject(new Error("ws closed"));
      }
      this.pending.clear();
    };
  }

  request(method: string, params?: unknown, timeoutMs = 60000): Promise<unknown> {
    if (!this.connected || !this.ws) return Promise.reject(new Error("ws not connected"));
    const id = this.nextId++;
    const payload = JSON.stringify({ id, method, params });
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.has(id)) {
          this.pending.delete(id);
          reject(new Error(`rpc timeout: ${method}`));
        }
      }, timeoutMs);
      this.pending.set(id, {
        resolve: resolve as (v: unknown) => void,
        reject,
        timer,
      });
      try {
        this.ws!.send(payload);
      } catch (e) {
        clearTimeout(timer);
        this.pending.delete(id);
        throw e;
      }
    });
  }

  notify(method: string, params?: unknown) {
    this.ws?.send(JSON.stringify({ method, params }));
  }

  /**
   * 握手（`initialize` + `initialized` 通知），幂等：
   * - 已握手直接 resolve；握手进行中返回同一 promise；
   * - app-server 对同一连接第二次 `initialize` 返回 `-32600 Already initialized`，
   *   首屏多个并发调用（Composer `model/list` + Sidebar `thread/list` …）必须去重，
   *   否则除第一个外全部抛错、被 `ensureConnected` 吞成 false，表现为数据静默为空。
   */
  initialize(): Promise<void> {
    if (this.initialized) return Promise.resolve();
    if (this.initializing) return this.initializing;
    this.initializing = (async () => {
      await this.request("initialize", {
        clientInfo: { name: "xiaoq-web-ui", version: "0.1.0" },
        capabilities: { experimentalApi: true },
      });
      this.notify("initialized");
      this.initialized = true;
      this.handshakeCount++;
    })().finally(() => {
      this.initializing = null;
    });
    return this.initializing;
  }

  /** 当前连接是否已握手（`ensureConnected` 判定是否需要 initialize）。 */
  get handshaken(): boolean {
    return this.initialized && this.connected;
  }

  /** Changes when a new initialized connection can have missed notifications. */
  get connectionGeneration(): number {
    return this.handshakeCount;
  }

  threadList(cwd: string, limit = 50): Promise<ThreadListResult> {
    // NOTE: modelProviders: [] means ALL providers. Omitting it makes the
    // server filter by its own configured provider (thread_processor.rs),
    // which hides threads created under other providers (e.g. deepseek).
    // Wire keys are camelCase (serde rename_all); values for sort enums
    // are snake_case (recency_at/desc). Recency = last turn start/complete,
    // so opening a thread (resume) neither retimes nor reorders the list.
    return this.request("thread/list", {
      cwd,
      limit,
      modelProviders: [],
      sortKey: "recency_at",
      sortDirection: "desc",
    }) as Promise<ThreadListResult>;
  }

  threadListAll(limit = 100): Promise<ThreadListResult> {
    // 渠道对话的 thread 多由服务端 channel 建（cwd 与当前工作区不一致），
    // 此处故意省略 cwd，取全量后再按绑定 threadId 求交。
    return this.request("thread/list", {
      limit,
      modelProviders: [],
      sortKey: "recency_at",
      sortDirection: "desc",
    }) as Promise<ThreadListResult>;
  }

  threadStart(
    cwd: string,
    opts?: {
      model?: string;
      modelProvider?: string;
      sandbox?: string;
      approvalPolicy?: unknown;
      effort?: string;
      summary?: string;
    },
  ): Promise<{ thread: { id: string } }> {
    const params: Record<string, unknown> = { cwd };
    if (opts?.model) params.model = opts.model;
    if (opts?.modelProvider) params.modelProvider = opts.modelProvider;
    // Full-usable: sandbox + approvalPolicy decide the tool surface.
    // workspace-write is required for apply_patch; read-only often leaves only exec_command.
    if (opts?.sandbox) params.sandbox = opts.sandbox;
    if (opts?.approvalPolicy) params.approvalPolicy = opts.approvalPolicy;
    if (opts?.effort) params.effort = opts.effort;
    if (opts?.summary) params.summary = opts.summary;
    return this.request("thread/start", params) as Promise<{
      thread: { id: string };
    }>;
  }

  turnStart(
    threadId: string,
    input: string | unknown[],
    opts?: {
      model?: string;
      sandboxPolicy?: unknown;
      approvalPolicy?: unknown;
      effort?: string;
      cwd?: string;
    },
  ): Promise<unknown> {
    // turn/start.input is Vec<UserInput>; text turns use {type:"text", text}.
    // Accept a prebuilt UserInput[] for image/skill/mention support.
    const userInput = typeof input === "string" ? [{ type: "text", text: input }] : input;
    const params: Record<string, unknown> = { threadId, input: userInput };
    if (opts?.model) params.model = opts.model;
    if (opts?.sandboxPolicy) params.sandboxPolicy = opts.sandboxPolicy;
    if (opts?.approvalPolicy) params.approvalPolicy = opts.approvalPolicy;
    if (opts?.effort) params.effort = opts.effort;
    if (opts?.cwd) params.cwd = opts.cwd;
    return this.request("turn/start", params);
  }

  threadSettingsUpdate(
    threadId: string,
    settings: {
      model?: string | null;
      sandboxPolicy?: unknown;
      approvalPolicy?: unknown;
      effort?: string | null;
      summary?: string | null;
      cwd?: string | null;
    },
  ): Promise<unknown> {
    // Overrides for subsequent turns (thread.rs ThreadSettingsUpdateParams).
    return this.request("thread/settings/update", { threadId, ...settings });
  }

  threadSettingsUpdateModel(threadId: string, model: string): Promise<unknown> {
    // Back-compat wrapper.
    return this.threadSettingsUpdate(threadId, { model });
  }

  turnInterrupt(threadId: string, turnId: string): Promise<unknown> {
    return this.request("turn/interrupt", { threadId, turnId });
  }

  threadArchive(threadId: string): Promise<unknown> {
    return this.request("thread/archive", { threadId });
  }

  threadUnarchive(threadId: string): Promise<unknown> {
    return this.request("thread/unarchive", { threadId });
  }

  threadSetName(threadId: string, name: string): Promise<unknown> {
    return this.request("thread/name/set", { threadId, name });
  }

  threadFork(threadId: string, turnId?: string): Promise<unknown> {
    return this.request(
      "thread/fork",
      turnId ? { threadId, turnId } : { threadId },
    );
  }

  threadCompact(threadId: string): Promise<unknown> {
    return this.request("thread/compact/start", { threadId });
  }

  threadSearch(searchTerm: string, limit = 20): Promise<unknown> {
    return this.request("thread/search", { searchTerm, limit });
  }

  threadDelete(threadId: string): Promise<unknown> {
    return this.request("thread/delete", { threadId });
  }

  threadRead(threadId: string, includeTurns = true, timeoutMs?: number): Promise<{ thread: Record<string, unknown>; readState?: unknown }> {
    return this.request("thread/read", { threadId, includeTurns }, timeoutMs) as Promise<{
      thread: Record<string, unknown>;
      readState?: unknown;
    }>;
  }

  threadMarkRead(threadId: string, expectedRevision: string): Promise<unknown> {
    return this.request("thread/readState/update", { threadId, expectedRevision, operation: { type: "read" } });
  }

  configRead(): Promise<Record<string, unknown>> {
    return this.request("config/read", {}) as Promise<Record<string, unknown>>;
  }

  configRequirements(): Promise<Record<string, unknown>> {
    // Allowed values for model/sandbox/approval/etc (config.rs).
    return this.request("configRequirements/read", {}) as Promise<Record<string, unknown>>;
  }

  permissionProfiles(): Promise<Record<string, unknown>> {
    return this.request("permissionProfile/list", {}) as Promise<Record<string, unknown>>;
  }

  collaborationModes(): Promise<Record<string, unknown>> {
    return this.request("collaborationMode/list", {}) as Promise<Record<string, unknown>>;
  }

  modelList(): Promise<Record<string, unknown>> {
    return this.request("model/list", {}) as Promise<Record<string, unknown>>;
  }

  fsReadDirectory(path: string): Promise<{ entries: unknown[] }> {
    return this.request("fs/readDirectory", { path }) as Promise<{
      entries: unknown[];
    }>;
  }
}

let singleton: XiaoQWsClient | null = null;

export function getWsClient(url: string): XiaoQWsClient {
  if (!singleton || singleton.url !== url) singleton = new XiaoQWsClient(url);
  return singleton;
}
