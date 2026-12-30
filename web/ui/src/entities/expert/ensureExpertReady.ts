// 输入框选中专家后的静默就绪检查（无 UI，不弹召唤弹窗）。
// 覆盖 `/` 弹窗 + 工具栏专家下拉共用的 `insertExpertOption` 插入后：
// 专家未装则静默安装，依赖技能缺失/被禁用则 3 轮补装/启用（与 `ExpertPanel.onSummon` 同口径）。
// 失败只抛错由调用方 `console.warn`，不阻塞输入、不中断发送。

import { ApiError } from "../../shared/lib/io";
import { fetchSkills, setSkillEnabled } from "../../api/xiaoq";
import { downloadSkillBySlug, fetchSkillLatest, installSkillZip } from "../skillMarket/api";
import { fetchExpertSkills, installExpert, isExpertInstalled } from "./api";
import type { SkillMatchResult } from "./types";

export interface EnsureExpertReadyParams {
  slug: string;
  expertVersion?: string;
  cwd: string;
}

function isSkillMatchResult(value: SkillMatchResult): boolean {
  return typeof value?.skill?.slug === "string" &&
    ["installed", "disabled", "not-installed"].includes(value.status);
}

async function runEnsure({ slug: rawSlug, expertVersion, cwd }: EnsureExpertReadyParams): Promise<void> {
  const workspace = cwd.trim();
  let slug = rawSlug.trim();
  if (!slug || !workspace) return;

  if (!(await isExpertInstalled(slug))) {
    try {
      const installed = await installExpert(
        {
          expertSlug: slug,
          ...(expertVersion?.trim() ? { expertVersion: expertVersion.trim() } : {}),
        },
        { timeoutMs: 120_000 },
      );
      slug = installed.slug || slug;
    } catch (error) {
      if (!(error instanceof ApiError && error.status === 409)) throw error;
    }
  }

  async function checkSkills() {
    const { items, live } = await fetchSkills(workspace, true);
    if (!live) throw new Error("无法检查本地技能，请重试");
    const disabled = new Map<string, (typeof items)[number]>();
    for (const skill of items) {
      if (skill.enabled !== false) continue;
      const folder = skill.path?.split(/[\\/]/).at(-2);
      for (const key of [skill.name, folder]) {
        if (key?.trim()) disabled.set(key.trim().toLowerCase(), skill);
      }
    }
    const results = await fetchExpertSkills(slug, workspace, [...disabled.keys()]);
    if (!Array.isArray(results) || !results.every(isSkillMatchResult)) {
      throw new Error("无法确认专家技能安装状态，请重试");
    }
    return { results, disabled };
  }

  let checked = await checkSkills();
  let pending = checked.results.filter((item) => item.status !== "installed");
  const maxRounds = 3;
  for (let round = 0; pending.length > 0 && round < maxRounds; round++) {
    for (const { skill, status } of pending) {
      const skillSlug = skill.slug.trim();
      try {
        if (status === "disabled") {
          const local = checked.disabled.get(skillSlug.toLowerCase());
          await setSkillEnabled({
            path: local?.path,
            name: local?.name ?? skillSlug,
            enabled: true,
          });
        } else {
          const latest = await fetchSkillLatest(skillSlug).catch(() => undefined);
          const version = latest?.version;
          const blob = await downloadSkillBySlug({ slug: skillSlug, version }, { timeoutMs: 120_000 });
          await installSkillZip({
            cwd: workspace,
            blob,
            slug: skillSlug,
            version,
            dirName: skillSlug,
            displayName: latest?.skillName?.trim() || skill.skillName?.trim(),
            root: "global",
            source: "market",
          });
        }
      } catch {
        // 留到本轮结束统一重查，下一轮再试。
      }
    }
    checked = await checkSkills();
    pending = checked.results.filter((item) => item.status !== "installed");
    if (pending.length > 0 && round + 1 < maxRounds) {
      await new Promise<void>((resolve) => setTimeout(resolve, 1000));
    }
  }

  if (pending.length > 0) {
    const names = pending.slice(0, 3).map(({ skill }) => skill.skillName || skill.slug);
    throw new Error(`以下技能尚未就绪：${names.join("、")}${pending.length > 3 ? "…" : ""}`);
  }
}

// 按 `cwd::slug` 并发去重：同一专家短时间内多次选中只跑一次后台任务。
const inflight = new Map<string, Promise<void>>();

export function ensureExpertReady(params: EnsureExpertReadyParams): Promise<void> {
  const key = `${params.cwd.trim()}::${params.slug.trim().toLowerCase()}`;
  const running = inflight.get(key);
  if (running) return running;
  const task = runEnsure(params).finally(() => {
    if (inflight.get(key) === task) inflight.delete(key);
  });
  inflight.set(key, task);
  return task;
}
