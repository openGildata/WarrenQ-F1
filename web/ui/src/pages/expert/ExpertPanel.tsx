// 专家智库 React 版（对标源 expert-center.ts，React 重写）。
// 结构：banner + 吸顶搜索/分类 + 分组卡片网格 + 详情弹窗。
// 数据经 entities/expert（本地 `/api/experts/*` 优先，远端 `expert` 族回退）；
// 召唤真三态：`installed/disabled/not-installed`，`cwd` 必传已登记，`disabledSkills` 来自 小Q `skills/list`。

import { useEffect, useMemo, useRef, useState } from "react";
import "./expert-center.css";
import bannerText from "../../assets/expert/expert-text.png";
import bannerFigure from "../../assets/expert/expert@1x.png";
import emptyImg from "../../assets/expert/empty.png";
import {
  fetchExpertCategories,
  fetchExpertList,
  fetchExpertSkills,
  fetchLocalExpert,
  installExpert,
  isExpertInstalled,
  markExpertSummoned,
  pickMockPrompts,
} from "../../entities/expert/api";
import type { ExpertCategory, ExpertInfo, SkillMatchResult } from "../../entities/expert/types";
import { fetchSkills, setSkillEnabled } from "../../api/xiaoq";
import {
  downloadSkillBySlug,
  fetchSkillLatest,
  installSkillZip,
} from "../../entities/skillMarket/api";

import { currentWorkspace, useWebStore } from "../../app/store";
import { navigate } from "../../app/routing";
import { Button } from "../../shared/ui-kit/Button";
import {
  ApiError,
  getExplicitToken,
  subscribeExplicitToken,
} from "../../shared/lib/io";
import { CategoryFilter } from "./components/CategoryFilter";
import { ExpertCard } from "./components/ExpertCard";
import { ExpertDetailDialog } from "./components/ExpertDetailDialog";
import { ExpertSearch } from "./components/ExpertSearch";

type SummonSkillState = "installing" | "installed" | "failed";

interface SummonDialog {
  expert: ExpertInfo;
  step: "checking" | "expert" | "skills" | "failed";
  skills: { slug: string; name: string; state: SummonSkillState }[];
  message?: string;
  initialText?: string;
}

function isSkillMatchResult(value: SkillMatchResult): boolean {
  return typeof value?.skill?.slug === "string" &&
    ["installed", "disabled", "not-installed"].includes(value.status);
}

function summonErrorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 0) return "请求超时，请重试";
    if (error.status === 401) return "请登录后重试";
    const body = error.body as { error?: unknown } | null;
    if (typeof body?.error === "string") return body.error;
  }
  return error instanceof Error ? error.message : "召唤专家失败，请重试";
}

export function ExpertPanel() {
  const [categories, setCategories] = useState<ExpertCategory[]>([]);
  const [experts, setExperts] = useState<ExpertInfo[]>([]);
  const [selectedCategoryId, setSelectedCategoryId] = useState<string | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [loading, setLoading] = useState(true);
  const [listLoading, setListLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [detailExpertId, setDetailExpertId] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [dialog, setDialog] = useState<SummonDialog | null>(null);
  const activeSummon = useRef<symbol | null>(null);
  const [apiToken, setApiToken] = useState<string | null>(() => getExplicitToken());
  const hasToken = Boolean(apiToken);

  const { workspaces, currentWorkspaceId } = useWebStore();
  const ws = currentWorkspace(workspaces, currentWorkspaceId);
  const cwd = ws?.cwd ?? null;

  const requestIdRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  // 分类只拉一次（entities 层 5min 缓存），列表用 AbortController 取消过期。
  async function loadCategoriesOnce() {
    try {
      const cats = await fetchExpertCategories();
      setCategories(cats);
    } catch {
      // 本地+远端都失败时保持空分类，不挡列表。
      setCategories([]);
    }
  }

  async function loadList(categoryId: string | null, q: string, showFullLoading = false) {
    const requestId = (requestIdRef.current += 1);
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    if (showFullLoading) setLoading(true);
    else setListLoading(true);
    setError(null);
    try {
      const list = await fetchExpertList(
        { expertTypeId: categoryId, expertName: q, cwd },
        { signal: controller.signal },
      );
      if (requestIdRef.current !== requestId) return;
      setExperts(list);
    } catch (e) {
      if (requestIdRef.current !== requestId) return;
      if (e instanceof DOMException && e.name === "AbortError") return;
      if (e instanceof Error && e.name === "AbortError") return;
      setError(e instanceof Error ? e.message : "加载专家列表失败");
      setExperts([]);
    } finally {
      if (requestIdRef.current === requestId) {
        setLoading(false);
        setListLoading(false);
      }
    }
  }

  useEffect(() => subscribeExplicitToken(setApiToken), []);

  useEffect(() => () => { activeSummon.current = null; }, []);

  useEffect(() => {
    void loadCategoriesOnce();
    void loadList(null, "", true);
    return () => abortRef.current?.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [apiToken]);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 2600);
    return () => clearTimeout(t);
  }, [toast]);

  function onSelectCategory(id: string | null) {
    setSelectedCategoryId(id);
    void loadList(id, searchQuery);
  }

  function onSearch(q: string) {
    setSearchQuery(q);
    void loadList(selectedCategoryId, q);
  }

  async function goChat(expert: ExpertInfo, slug: string, id: string, initialText?: string) {
    void markExpertSummoned({
      id,
      slug,
      name: expert.expertName,
      pictureUrl: expert.expertPictureUrl,
    });
    setDialog(null);
    // 云端列表无目录：按 slug/id 回查本地已安装表补 installPath/agentsMdPath，
    // 与 `/` 添加、下拉添加同口径（`installedOnly=true`）。
    let local = await fetchLocalExpert(slug, cwd).catch(() => null);
    if (!local && id !== slug) {
      local = await fetchLocalExpert(id, cwd).catch(() => null);
    }
    const installPath = local?.installPath?.trim() || expert.installPath?.trim() || "";
    const agentsMdPath = local?.agentsMdPath?.trim() || expert.agentsMdPath?.trim() || "";
    const st = useWebStore.getState();
    st.setPendingSkill(null);
    st.setPendingExpert({
      expertId: id,
      slug,
      name: expert.expertName,
      pictureUrl: expert.expertPictureUrl,
      ...(installPath ? { installPath } : {}),
      ...(agentsMdPath ? { agentsMdPath } : {}),
    });
    if (initialText?.trim()) {
      st.setPendingHomeText({ text: initialText });
    }
    navigate("home");
  }

  function onSummon(id: string, options?: { initialText?: string }) {
    const expert = experts.find((item) => item.id === id) ??
      (dialog?.expert.id === id ? dialog.expert : undefined);
    if (!expert || activeSummon.current) return;

    const attempt = Symbol();
    activeSummon.current = attempt;
    const initialText = options?.initialText?.trim() ? options.initialText : undefined;
    setDetailExpertId(null);
    setDialog({ expert, step: "checking", skills: [], ...(initialText ? { initialText } : {}) });

    function updateDialog(update: Partial<SummonDialog>) {
      if (activeSummon.current === attempt) {
        setDialog((current) => current && { ...current, ...update });
      }
    }

    void (async () => {
      try {
        if (!cwd) throw new Error("请选择工作区后重试");
        const workspace = cwd;
        let slug = expert.expertSlug?.trim() || expert.id;
        let expertId = expert.id;

        if (!(await isExpertInstalled(slug))) {
          if (activeSummon.current !== attempt) return;
          updateDialog({ step: "expert" });
          try {
            const installed = await installExpert({
              expertSlug: slug,
              expertVersion: expert.expertVersion?.trim() || undefined,
            }, { timeoutMs: 120_000 });
            slug = installed.slug || slug;
            expertId = String(installed.agentId || expertId);
          } catch (error) {
            // 其他召唤可能已经装好专家，下面用本地技能检查确认。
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
        const progress = new Map<string, SummonDialog["skills"][number]>();
        function reportSkills() {
          updateDialog({ step: "skills", skills: [...progress.values()] });
        }
        const maxRounds = 3;
        for (let round = 0; pending.length > 0 && round < maxRounds; round++) {
          for (const { skill } of pending) {
            progress.set(skill.slug, {
              slug: skill.slug,
              name: skill.skillName || skill.slug,
              state: "installing",
            });
          }
          reportSkills();

          for (const { skill, status } of pending) {
            if (activeSummon.current !== attempt) return;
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
                if (activeSummon.current !== attempt) return;
                const version = latest?.version;
                const blob = await downloadSkillBySlug({ slug: skillSlug, version }, { timeoutMs: 120_000 });
                if (activeSummon.current !== attempt) return;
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
              // 重新读取本地状态后再决定重试哪些技能，也能处理其他请求已完成的安装。
            }
          }

          if (activeSummon.current !== attempt) return;
          checked = await checkSkills();
          pending = checked.results.filter((item) => item.status !== "installed");
          const missing = new Set(pending.map(({ skill }) => skill.slug));
          const pendingState = round + 1 === maxRounds ? "failed" : "installing";
          for (const [key, item] of progress) {
            progress.set(key, { ...item, state: missing.has(key) ? pendingState : "installed" });
          }
          reportSkills();
          if (pending.length > 0 && round + 1 < maxRounds) {
            await new Promise<void>((resolve) => setTimeout(resolve, 1000));
          }
        }

        if (pending.length > 0) {
          const names = pending.slice(0, 3).map(({ skill }) => skill.skillName || skill.slug);
          throw new Error(`以下技能尚未就绪：${names.join("、")}${pending.length > 3 ? "…" : ""}`);
        }
        if (activeSummon.current === attempt) void goChat(expert, slug, expertId, initialText);
      } catch (error) {
        updateDialog({ step: "failed", message: summonErrorMessage(error) });
      } finally {
        if (activeSummon.current === attempt) activeSummon.current = null;
      }
    })();
  }

  function handleDetailPrompt(id: string, prompt: string) {
    const expert = experts.find((item) => item.id === id) ?? detailExpert;
    if (!expert) {
      setDetailExpertId(null);
      return;
    }
    // 示例提问走召唤逻辑：先装专家/补技能，成功后回填用例文本再跳 home。
    onSummon(expert.id, { initialText: prompt });
  }

  const typeMap = useMemo(() => new Map(categories.map((c) => [c.id, c.typeName])), [categories]);
  const categorized = useMemo(
    () =>
      categories
        .map((category) => ({
          category,
          list: experts.filter((e) => e.expertTypeId === category.id),
        }))
        .filter((g) => g.list.length > 0),
    [categories, experts],
  );
  const uncategorized = useMemo(() => experts.filter((e) => !typeMap.has(e.expertTypeId)), [experts, typeMap]);
  const detailExpert = detailExpertId ? (experts.find((e) => e.id === detailExpertId) ?? null) : null;

  function retry() {
    void loadCategoriesOnce();
    void loadList(selectedCategoryId, searchQuery, true);
  }

  return (
    <div className="expert-center">
      <div className="expert-center-wrapper-header">
        <div className="expert-center__banner">
          <div className="expert-center__banner-wrapper">
            <img className="banner-text" src={bannerText} alt="专家智库" />
            <img className="banner-1x" src={bannerFigure} alt="" />
          </div>
        </div>
      </div>
      <div className="expert-center-sticky">
        <div className="expert-center__search">
          <span>专家智库</span>
          <ExpertSearch query={searchQuery} onSearch={onSearch} />
        </div>
        <div className="expert-center__header">
          <div className="expert-center__categories">
            <CategoryFilter categories={categories} selectedId={selectedCategoryId} onSelect={onSelectCategory} />
          </div>
        </div>
      </div>

      <div className="expert-center-wrapper-body">
        {!hasToken && (
          <div className="muted" style={{ padding: "0 0 8px" }}>
            本地专家无需登录即可查看；上游市场需先登录，登录后自动注入。
          </div>
        )}
        {listLoading && !loading && (
          <div className="muted" style={{ padding: "0 0 8px" }}>
            搜索中…
          </div>
        )}
        {loading ? (
          <div className="expert-center__loading">加载中…</div>
        ) : error ? (
          <div className="expert-center__error">
            <p>{error}</p>
            <Button type="primary" onClick={retry}>
              刷新
            </Button>
          </div>
        ) : experts.length === 0 ? (
          searchQuery ? (
            <div className="expert-center__empty">
              <img src={emptyImg} alt="" style={{ width: 128 }} />
              <div className="expert-center__empty-text-group">
                <p className="expert-center__empty-text">没找到匹配的专家</p>
                <p className="expert-center__empty-subtitle">试试其他关键词</p>
              </div>
            </div>
          ) : (
            <div className="expert-center__empty">
              <img src={emptyImg} alt="" style={{ width: 128 }} />
              <div className="expert-center__empty-text-group">
                <p className="expert-center__empty-text">暂无专家</p>
              </div>
            </div>
          )
        ) : selectedCategoryId === null && !searchQuery ? (
          <div className="expert-center__category-groups">
            {categorized.map(({ category, list }) => (
              <section key={category.id} className="expert-center__category-group">
                <button type="button" className="expert-center__category-heading" onClick={() => onSelectCategory(category.id)}>
                  {category.typeName}
                  <span aria-hidden="true">
                    <svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none">
                      <path d="M13 8H2" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" strokeLinejoin="round" />
                      <path d="M10 12L13.7172 8.28285C13.8734 8.12664 13.8734 7.87337 13.7172 7.71716L10 4.00001" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" strokeLinejoin="round" />
                    </svg>
                  </span>
                </button>
                <div className="expert-center__grid">
                  {list.map((expert) => (
                    <ExpertCard
                      key={expert.id}
                      expert={{ ...expert, expertTypeName: typeMap.get(expert.expertTypeId) ?? "" }}
                      searchQuery={searchQuery}
                      onSummon={onSummon}
                      onViewDetail={setDetailExpertId}
                    />
                  ))}
                </div>
              </section>
            ))}
            {uncategorized.length > 0 && (
              <div className="expert-center__grid">
                {uncategorized.map((expert) => (
                  <ExpertCard
                    key={expert.id}
                    expert={{ ...expert, expertTypeName: "" }}
                    searchQuery={searchQuery}
                    onSummon={onSummon}
                    onViewDetail={setDetailExpertId}
                  />
                ))}
              </div>
            )}
          </div>
        ) : (
          <div className="expert-center__grid">
            {experts.map((expert) => (
              <ExpertCard
                key={expert.id}
                expert={{ ...expert, expertTypeName: typeMap.get(expert.expertTypeId) ?? "" }}
                searchQuery={searchQuery}
                onSummon={onSummon}
                onViewDetail={setDetailExpertId}
              />
            ))}
          </div>
        )}
      </div>

      {detailExpert && (
        <ExpertDetailDialog
          expert={{ ...detailExpert, expertTypeName: typeMap.get(detailExpert.expertTypeId) ?? "" }}
          prompts={
            detailExpert.prompts && detailExpert.prompts.length > 0
              ? detailExpert.prompts
              : (detailExpert.expertTestSampleList ?? pickMockPrompts(detailExpert.id, detailExpert.expertSlug))
          }
          onClose={() => setDetailExpertId(null)}
          onSummon={(id) => onSummon(id)}
          onPrompt={(_id: string, p: string) => handleDetailPrompt(detailExpert.id, p)}
        />
      )}
      {dialog && (
        <div className="detail-dialog">
          <div className="summon-dialog__panel" role="dialog" aria-modal="true" aria-labelledby="expert-summon-title">
            <div className="summon-dialog__hero">
              {typeMap.get(dialog.expert.expertTypeId) && (
                <span className="summon-dialog__bubble summon-dialog__bubble--type">
                  {typeMap.get(dialog.expert.expertTypeId)}
                </span>
              )}
              <div className="summon-dialog__avatar">
                {dialog.expert.expertPictureUrl ? (
                  <img src={dialog.expert.expertPictureUrl} alt={dialog.expert.expertName} />
                ) : (
                  <span className="summon-dialog__avatar-placeholder" aria-hidden="true">🧑‍💼</span>
                )}
              </div>
              <span className="summon-dialog__bubble summon-dialog__bubble--name">{dialog.expert.expertName}</span>
            </div>
            <div className="summon-dialog__body">
              <h2 id="expert-summon-title" className="summon-dialog__title">
                {dialog.step !== "failed" && <span className="summon-dialog__spinner" aria-hidden="true" />}
                {dialog.step === "failed" ? "召唤失败" : "正在为您召唤专家"}
              </h2>
              {dialog.step === "checking" && <p className="summon-dialog__message" role="status">正在检查本地安装…</p>}
              {dialog.step === "expert" && <p className="summon-dialog__message" role="status">正在安装专家…</p>}
              {dialog.skills.length > 0 && (
                <ul className="summon-dialog__skills" aria-live="polite">
                  {dialog.skills.map((skill) => (
                    <li key={skill.slug} className={`summon-dialog__skill is-${skill.state}`}>
                      <span className="summon-dialog__skill-icon" aria-hidden="true">
                        {skill.state === "installing" && <span className="summon-dialog__spinner summon-dialog__spinner--small" />}
                        {skill.state === "installed" && "✓"}
                        {skill.state === "failed" && "×"}
                      </span>
                      <span className="summon-dialog__skill-text">
                        {skill.state === "installing" && <>正在安装「{skill.name}」技能…</>}
                        {skill.state === "installed" && <>「{skill.name}」技能已就绪</>}
                        {skill.state === "failed" && <>「{skill.name}」技能未就绪</>}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              {dialog.step === "failed" && (
                <>
                  <p className="summon-dialog__message" role="alert">{dialog.message}</p>
                  <div className="summon-dialog__actions">
                    <Button type="default" onClick={() => setDialog(null)}>关闭</Button>
                    <Button type="primary" onClick={() => onSummon(dialog.expert.id, dialog.initialText ? { initialText: dialog.initialText } : undefined)}>重试</Button>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>
      )}
      {toast && <div className="expert-center-toast">{toast}</div>}
    </div>
  );
}
