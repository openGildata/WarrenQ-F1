import { useEffect, useState } from "react";
import type { ChatMsg } from "../../api/items";
import { isAbsoluteLocalPath } from "../../shared/lib/mediaUrl";
import { fileName } from "../artifacts/files";
import { getFileIconSvg } from "../composer/fileIcons";
import "./session-files.css";

// 图片也包含在申报文件中。卡片与侧栏共用这份清单，保留模型给出的顺序。
export function collectSessionArtifacts(msgs: ChatMsg[], cwd?: string): Set<string> {
  const paths = new Set<string>();
  for (const msg of msgs) {
    if (msg.kind !== "functionCallOutput") continue;
    for (const file of msg.files ?? []) {
      if (file.kind !== "reported") continue;
      let path = file.path.trim().replace(/^\/(?=[a-z]:[\\/])/i, "");
      if (!path || /^(?:[a-z]+:|\/\/)/i.test(path) && !/^[a-z]:[\\/]/i.test(path)) continue;
      if (!isAbsoluteLocalPath(path)) {
        if (!cwd) continue;
        path = cwd.replace(/[\\/]+$/, "") + (cwd.includes("\\") ? "\\" : "/") + path.replace(/^\.[\\/]/, "");
      }
      paths.add(path);
      if (paths.size >= 100) return paths;
    }
  }
  return paths;
}

function CopyPathButton({ path }: { path: string }) {
  const [state, setState] = useState<"idle" | "done" | "error">("idle");
  const label = state === "done" ? "已复制" : state === "error" ? "复制失败" : "复制";
  return (
    <button
      type="button"
      className="chat-artifact-item__copy"
      title={label}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation();
        void Promise.resolve().then(() => navigator.clipboard.writeText(path))
          .then(() => {
            setState("done");
            window.setTimeout(() => setState("idle"), 1500);
          })
          .catch(() => {
            setState("error");
            window.setTimeout(() => setState("idle"), 1500);
          });
      }}
    >
      {label}
    </button>
  );
}

export function SessionFilesPanel({
  paths, onPreview,
}: {
  paths: string[];
  onPreview: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const signature = paths.join("\0");
  useEffect(() => setExpanded(false), [signature]);
  if (paths.length === 0) return null;
  return (
    <div className="chat-artifacts" aria-label={"任务产出 " + paths.length + " 个"}>
      <div className="chat-artifacts__title">任务产出</div>
      <div className="chat-artifacts__list">
        {(expanded ? paths : paths.slice(0, 4)).map((path) => (
          <div
            key={path}
            className="chat-artifact-item"
            role="button"
            tabIndex={0}
            title={path}
            onClick={() => onPreview(path)}
            onKeyDown={(e) => {
              if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
                e.preventDefault();
                onPreview(path);
              }
            }}
          >
            <span
              className="chat-artifact-item__icon"
              aria-hidden="true"
              dangerouslySetInnerHTML={{ __html: getFileIconSvg(fileName(path)) }}
            />
            <span className="chat-artifact-item__name">{fileName(path)}</span>
            <CopyPathButton path={path} />
          </div>
        ))}
      </div>
      {paths.length > 4 && (
        <button
          type="button"
          className="chat-artifacts__more"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
        >
          {expanded ? "收起" : "展开其余 " + (paths.length - 4) + " 个"}
        </button>
      )}
    </div>
  );
}
