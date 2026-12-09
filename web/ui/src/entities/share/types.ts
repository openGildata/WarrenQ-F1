// 对话分享截图数据层（对标源 `control-ui-contract.ts` 的 job 模型）。
// 后端：`web/server/src/handlers/share.rs`。
// 一域一目录，只做数据（`06 §2`）：无 JSX。

/** `GET /api/share/capability`：当前系统是否支持后台截图。 */
export interface ShareCapability {
  supported: boolean;
  os: string;
  edgeFound: boolean;
  edgePath?: string | null;
  reason?: string | null;
}

/** 分享轮次（前端 `useShareRounds` 产出，后端 `ShareRoundInput` 对应）。 */
export interface ShareRoundInput {
  userText: string;
  assistantText: string;
  userImages: string[];
  assistantImages: string[];
}

/** `POST /api/share/jobs` 响应。 */
export interface ShareJobCreated {
  jobId: string;
  token: string;
  expiresAt: number;
}

export type ShareJobStatus = "pending" | "rendering" | "ready" | "failed";

/** `GET /api/share/jobs/{id}` 响应。 */
export interface ShareJobState {
  status: ShareJobStatus;
  error?: string | null;
}
