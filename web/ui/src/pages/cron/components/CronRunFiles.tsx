import { useState } from "react";
import { revealCronRunArtifact } from "../../../entities/cron/api";
import type { CronRunWithArtifacts } from "../../../entities/cron/types";
import { getFileIconSvg } from "../../../features/composer/fileIcons";
import { ApiError } from "../../../shared/lib/io";
import "./cron-run-files.css";

export function CronRunFiles({ run, limit, onRevealError }: {
  run: CronRunWithArtifacts;
  limit?: number;
  onRevealError?: (message: string) => void;
}) {
  const [opening, setOpening] = useState(false);
  const [errorMessage, setErrorMessage] = useState("");
  const files = limit == null ? run.artifacts : run.artifacts.slice(0, limit);

  async function reveal(artifactId: string) {
    if (opening) return;
    setOpening(true);
    setErrorMessage("");
    try {
      await revealCronRunArtifact(run.jobId, run.runAtMs, artifactId);
    } catch (error) {
      const body = error instanceof ApiError ? error.body : null;
      const message = body && typeof body === "object" && "error" in body && typeof body.error === "string"
        ? body.error
        : "打开产物文件夹失败，请重试";
      if (onRevealError) onRevealError(message);
      else setErrorMessage(message);
    } finally {
      setOpening(false);
    }
  }

  return (
    <div className="cron-run-files">
      <div className="cron-run-files__list">
        {files.map((file) => (
          <button
            key={file.id}
            type="button"
            className="cron-run-files__button"
            title={`在文件夹中定位 ${file.name}`}
            aria-disabled={opening}
            onClick={(event) => {
              event.stopPropagation();
              void reveal(file.id);
            }}
          >
            <span
              className="cron-run-files__icon"
              aria-hidden="true"
              dangerouslySetInnerHTML={{ __html: getFileIconSvg(file.name) }}
            />
            <span className="cron-run-files__name">{file.name}</span>
          </button>
        ))}
      </div>
      {errorMessage && <div className="cron-run-files__error" role="alert">{errorMessage}</div>}
    </div>
  );
}
