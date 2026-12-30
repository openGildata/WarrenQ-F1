import type { FileKind } from "./files";

export type Scope = { workspace: string; thread: string };
type Command = "open" | "reveal" | "readonly" | "commit" | "save";
type Payload = { path?: string; text?: string; readOnly?: boolean; user?: string };
export type DocumentEvent = {
  type: string; id?: string; request?: number; operation?: string; message?: string;
  url?: string; readOnly?: boolean; dirty?: boolean; kind?: FileKind; text?: string; copyPath?: string;
};
const responses: Record<Command, string> = {
  open: "opened", reveal: "revealed",
  readonly: "readonly", commit: "committed", save: "saved",
};
const disconnected = "文档预览出现异常，请重新打开文档。";
const modeFailed = "无法切换文档查看与编辑模式，请重新打开文档。";

// 同一侧栏只用一条连接，文档切换和写入由工作区顺序提交。
export class DocumentChannel {
  private socket: WebSocket;
  private serial = 0;
  private pending?: (event: DocumentEvent) => void;

  constructor(scope: Scope, private notify: (event: DocumentEvent) => void) {
    const protocol = location.protocol === "https:" ? "wss:" : "ws:";
    const path = [scope.workspace, scope.thread].map(encodeURIComponent).join("/");
    this.socket = new WebSocket(protocol + "//" + location.host + "/rpc/documents/" + path);
    this.socket.onmessage = (message) => {
      const event: DocumentEvent = JSON.parse(message.data);
      if (event.type === "reloaded" || event.operation === "initialize") {
        this.socket.close();
        return;
      }
      this.notify(event);
      this.pending?.(event);
    };
    this.socket.onclose = () => {
      this.pending?.({ type: "error", message: disconnected });
      this.notify({ type: "disconnected", message: disconnected });
    };
  }

  send(type: Command, id: string, extra: Payload = {}): Promise<DocumentEvent> {
    if (this.pending) return Promise.reject(new Error("请等待上一次文档操作完成。"));
    if (this.socket.readyState > WebSocket.OPEN) return Promise.reject(new Error(disconnected));
    const request = ++this.serial;
    const data = JSON.stringify({ type, id, request, ...extra });
    return new Promise((resolve, reject) => {
      const send = () => this.socket.send(data);
      const finish = () => {
        window.clearTimeout(timer);
        this.pending = undefined;
        this.socket.removeEventListener("open", send);
      };
      const timer = window.setTimeout(() => {
        finish();
        if (type === "save" && this.socket.readyState === WebSocket.OPEN) {
          this.socket.send(JSON.stringify({ type: "cancel", id, request }));
        }
        const message = type === "save" ? "保存超时，请检查原文件。编辑内容已保留。"
          : type === "open" ? "打开文档用时过长，请重新打开文档。"
          : type === "readonly" ? modeFailed : "文档操作超时，请重试。";
        reject(new Error(message));
      }, type === "open" || type === "save" ? 90000 : 15000);
      this.pending = (event) => {
        if (event.id && event.id !== id) return;
        // 宿主的只读切换事件不携带请求号，按文档和目标模式核对。
        if (event.request && event.request !== request) return;
        if (event.type === "error") {
          finish();
          const fallback = type === "open" ? "未能打开此文档，请稍后重试。"
            : type === "readonly" ? modeFailed : "文档操作失败，请重试。";
          reject(new Error(event.message || fallback));
        } else if (event.type === responses[type] && event.id === id &&
          (type !== "readonly" || event.readOnly === extra.readOnly)) {
          finish();
          resolve(event);
        }
      };
      if (this.socket.readyState === WebSocket.OPEN) send();
      else this.socket.addEventListener("open", send, { once: true });
    });
  }

  closeDocument(id: string) {
    if (this.socket.readyState === WebSocket.OPEN) {
      this.socket.send(JSON.stringify({ type: "close", id, request: ++this.serial }));
    }
  }

  dispose() {
    this.socket.onclose = this.socket.onmessage = null;
    this.pending?.({ type: "error", message: disconnected });
    this.socket.close();
  }
}
