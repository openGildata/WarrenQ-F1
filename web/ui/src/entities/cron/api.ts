// 定时任务 REST（统一IO requestJson，同源 /api/* + token自动注入 + 401劫持）。
// 后端：web/server/src/handlers/cron.rs（`GET/POST /api/cron/jobs` …）。
import { requestJson } from "../../shared/lib/io";

export interface CronWriteApproval {
  requestId: string;
  runId: string;
  jobName: string;
  paths: string[];
  reason?: string;
}

export function fetchCronWriteApprovals(signal: AbortSignal): Promise<CronWriteApproval[]> {
  return requestJson("GET", "/api/cron/approvals", undefined, { signal });
}

export function decideCronWriteApproval(
  approval: CronWriteApproval,
  decision: "allow" | "deny",
): Promise<void> {
  return requestJson(
    "POST",
    `/api/cron/approvals/${encodeURIComponent(approval.runId)}/${encodeURIComponent(approval.requestId)}`,
    { decision },
  );
}
import type {
  CreateCronJob, CronJob, CronRunWithArtifacts, CronStatusSnapshot, RunLogEntry, UpdateCronJob,
} from "./types";

export async function fetchCronStatus(): Promise<CronStatusSnapshot> {
  return requestJson<CronStatusSnapshot>("GET", "/api/cron/status");
}

export async function fetchCronJobs(): Promise<CronJob[]> {
  return requestJson<CronJob[]>("GET", "/api/cron/jobs");
}

export async function createCronJob(input: CreateCronJob): Promise<CronJob> {
  return requestJson<CronJob>("POST", "/api/cron/jobs", input);
}

export async function updateCronJob(id: string, patch: UpdateCronJob): Promise<CronJob> {
  return requestJson<CronJob>("PATCH", `/api/cron/jobs/${encodeURIComponent(id)}`, patch);
}

export async function deleteCronJob(id: string): Promise<void> {
  await requestJson<void>("DELETE", `/api/cron/jobs/${encodeURIComponent(id)}`);
}

/** 测试运行异步受理（202），按 runId 查询本次结果。 */
export interface RunAccepted {
  accepted: boolean;
  jobId: string;
  running: boolean;
  runId: string;
}

export async function runCronJob(id: string): Promise<RunAccepted> {
  // 后端应立即返回；给 30s 兜底（远大于实际耗时），避免历史 10s 默认超时误伤。
  return requestJson<RunAccepted>("POST", `/api/cron/jobs/${encodeURIComponent(id)}/run`, undefined, {
    timeoutMs: 30_000,
  });
}

export async function fetchCronRuns(id: string, limit = 50): Promise<RunLogEntry[]> {
  return requestJson<RunLogEntry[]>("GET", `/api/cron/jobs/${encodeURIComponent(id)}/runs?limit=${limit}`);
}

export async function fetchCronRun(id: string, runId: string): Promise<CronRunWithArtifacts | null> {
  const runs = await requestJson<CronRunWithArtifacts[]>(
    "GET",
    `/api/cron/jobs/${encodeURIComponent(id)}/runs?runId=${encodeURIComponent(runId)}&includeArtifacts=true`,
  );
  return runs.find((run) => run.runId === runId) ?? null;
}

export function fetchCronRunsWithArtifacts(
  id: string,
  limit: number,
  signal?: AbortSignal,
): Promise<CronRunWithArtifacts[]> {
  return requestJson("GET", `/api/cron/jobs/${encodeURIComponent(id)}/runs?limit=${limit}&includeArtifacts=true`, undefined, {
    signal,
  });
}

export function revealCronRunArtifact(id: string, runAtMs: number, artifactId: string): Promise<void> {
  return requestJson(
    "POST",
    `/api/cron/jobs/${encodeURIComponent(id)}/runs/${runAtMs}/artifacts/${encodeURIComponent(artifactId)}/reveal`,
  );
}

/**
 * 定时任务跑过的上游 threadId 集合（新→旧）。
 *
 * 侧栏给对话打「定时」标记用：`thread/list` 的 `threadSource` 当前不透出
 *（rollout 侧 `ThreadItem` 无该字段），但每轮运行的 `sessionId` 就是 threadId。
 * 失败返回空集合（不挡列表）。
 */
export async function fetchCronThreadIds(): Promise<Set<string>> {
  try {
    const body = await requestJson<unknown>("GET", "/api/cron/threads");
    const arr = Array.isArray(body) ? body : [];
    return new Set(arr.filter((x): x is string => typeof x === "string" && x.length > 0));
  } catch {
    return new Set();
  }
}
