// 对话分享 REST 薄封装（统一走 `shared/lib/io.ts`，见 `06 §4`）。
// 后端：`web/server/src/handlers/share.rs`。
import { requestJson } from "../../shared/lib/io";
import type {
  ShareCapability,
  ShareJobCreated,
  ShareJobState,
  ShareRoundInput,
} from "./types";

const POLL_INTERVAL_MS = 500;
const POLL_TIMEOUT_MS = 60_000;

function jobPath(jobId: string, suffix = ""): string {
  return `/api/share/jobs/${encodeURIComponent(jobId)}${suffix}`;
}

function withToken(path: string, token: string): string {
  const sep = path.includes("?") ? "&" : "?";
  return `${path}${sep}token=${encodeURIComponent(token)}`;
}

/** 当前系统是否支持后台截图（不支持直接 toast，不建 job）。 */
export function fetchShareCapability(): Promise<ShareCapability> {
  return requestJson<ShareCapability>("GET", "/api/share/capability");
}

export interface CreateShareJobInput {
  assistantName?: string;
  dateTimestamp?: number;
  rounds: ShareRoundInput[];
}

/** 建 job（后端即丢后台渲染，前端轮询状态）。 */
export function createShareJob(input: CreateShareJobInput): Promise<ShareJobCreated> {
  return requestJson<ShareJobCreated>("POST", "/api/share/jobs", {
    assistantName: input.assistantName ?? "",
    dateTimestamp: input.dateTimestamp ?? Date.now(),
    rounds: input.rounds,
  });
}

export function fetchShareJobState(jobId: string, token: string): Promise<ShareJobState> {
  return requestJson<ShareJobState>("GET", withToken(jobPath(jobId), token));
}

/** 轮询到 `ready`（500ms/60s，对标源 `share-image.ts`）。 */
export async function waitShareImageReady(jobId: string, token: string): Promise<void> {
  const startedAt = Date.now();
  for (;;) {
    const state = await fetchShareJobState(jobId, token);
    if (state.status === "ready") return;
    if (state.status === "failed") {
      throw new Error(state.error || "分享图片生成失败");
    }
    if (Date.now() - startedAt > POLL_TIMEOUT_MS) {
      throw new Error("分享图片生成超时，请重试");
    }
    await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
  }
}

/** `ready` 后取 PNG（Blob 由调用方落盘/预览）。 */
export async function fetchShareImageBlob(jobId: string, token: string): Promise<Blob> {
  const res = await fetch(withToken(jobPath(jobId, "/image"), token), {
    credentials: "same-origin",
    headers: { Accept: "image/png" },
  });
  if (!res.ok) {
    let reason = `图片下载失败（${res.status}）`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body?.error) reason = body.error;
    } catch {
      // ignore
    }
    throw new Error(reason);
  }
  return await res.blob();
}

/** 一步到位：建 job → 轮询 → 取图。 */
export async function generateSharePng(
  input: CreateShareJobInput,
): Promise<{ blob: Blob; dataUrl: string }> {
  const created = await createShareJob(input);
  await waitShareImageReady(created.jobId, created.token);
  const blob = await fetchShareImageBlob(created.jobId, created.token);
  const dataUrl = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error("读取图片失败"));
    reader.onloadend = () => resolve(String(reader.result ?? ""));
    reader.readAsDataURL(blob);
  });
  return { blob, dataUrl };
}
