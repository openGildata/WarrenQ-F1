import { XIAOQ_WS_URL } from "../../api/types";
import { getWsClient } from "../../api/ws-client";
import { ensureConnected } from "../../api/xiaoq";
import type { FsChangedNotification } from "../../codex-protocol/v2/FsChangedNotification";
import type { FsGetMetadataResponse } from "../../codex-protocol/v2/FsGetMetadataResponse";

let serial = 0;

// 区分文件被删除和连接暂时不可用，断线不能当成删除。
export async function fileVersion(path: string): Promise<string | null | undefined> {
  const client = getWsClient(XIAOQ_WS_URL);
  if (!client.handshaken) return;
  try {
    const meta = await client.request("fs/getMetadata", { path }, 2500) as FsGetMetadataResponse;
    return meta.isFile ? meta.createdAtMs + ":" + meta.modifiedAtMs : null;
  } catch (error) {
    if (error instanceof Error && /\(os error [23]\)/.test(error.message)) return null;
    return undefined;
  }
}

function pathKey(path: string) {
  const local = path.replace(/^\\\\\?\\/, "");
  return /^[a-z]:[\\/]/i.test(local) ? local.replace(/\\/g, "/").toLowerCase() : local;
}

// 监听父目录以覆盖临时文件重命名替换的保存方式，只接受当前文件的通知。
export function watchFile(path: string, changed: (version: string | null, notified: boolean) => boolean) {
  const client = getWsClient(XIAOQ_WS_URL);
  const key = pathKey(path);
  const parent = path.slice(0, Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1);
  const watchId = "artifact-" + ++serial;
  let stopped = false;
  let registered = -1;
  let pending = false;
  let running = false;
  let notified = false;
  let timer: number | undefined;

  function schedule(delay = 0) {
    if (stopped) return;
    window.clearTimeout(timer);
    timer = window.setTimeout(check, delay);
  }

  async function check() {
    if (stopped || document.hidden) return;
    if (running) { pending = true; return; }
    running = true;
    try {
      if (!client.handshaken && !await ensureConnected()) return;
      if (stopped) return;
      if (registered !== client.connectionGeneration) {
        const connection = client.connectionGeneration;
        try {
          await client.request("fs/watch", { watchId, path: parent }, 3000);
          registered = connection;
        } catch {
          // 监听不可用时仍通过低频版本检查处理文件变化。
        }
      }
      if (stopped) return;
      const version = await fileVersion(path);
      if (stopped || pending || document.hidden || version === undefined) return;
      if (changed(version, notified)) notified = false;
      else pending = true;
    } finally {
      running = false;
      if (pending) { pending = false; schedule(300); }
    }
  }

  const off = client.onNotification(({ method, params }) => {
    if (method !== "fs/changed") return;
    const event = params as FsChangedNotification;
    if (event?.watchId === watchId && event.changedPaths.some(p => pathKey(p) === key)) {
      notified = true;
      schedule(250);
    }
  });
  const resume = () => schedule();
  window.addEventListener("focus", resume);
  document.addEventListener("visibilitychange", resume);
  // 仅在前台检查当前文件，补偿断线、休眠和系统丢失的通知。
  const interval = window.setInterval(check, 5000);
  schedule();
  return () => {
    stopped = true;
    off();
    window.clearTimeout(timer);
    window.clearInterval(interval);
    window.removeEventListener("focus", resume);
    document.removeEventListener("visibilitychange", resume);
    if (client.handshaken) void client.request("fs/unwatch", { watchId }, 3000).catch(() => {});
  };
}
