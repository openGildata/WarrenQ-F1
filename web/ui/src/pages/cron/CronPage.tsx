// 定时任务独立页（React 重写，对标源 ui/src/ui/views/chat-standalone/cron-page.ts，
// 即 /home/cron 真身 renderCronManageStandalone 渲染的页面）。
// 结构：div.cron-page > div.cron-page__main（模板轮播 + 头部 + 列表 + 抽屉）
//   + 创建弹窗 + 删除确认 + 输出预览。数据走 entities/cron（后端 /api/cron/*）。
// 模板：从 CRON_TEMPLATES 渲染四张卡；buildTemplateDraft 将提示词预填到创建表单。
// 与源的差异（后端能力边界）：推送方式行按 delivery 原样渲染，
// 创建菜单“通过对话创建”跳到聊天页（无 prompt 预填）。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router";
import { listWorkspaces } from "../../api/workspaces";
import type { Workspace } from "../../api/types";
import {
  createCronJob,
  deleteCronJob,
  fetchCronJobs,
  fetchCronRun,
  fetchCronRunsWithArtifacts,
  fetchCronStatus,
  runCronJob,
  updateCronJob,
} from "../../entities/cron/api";
import type { CreateCronJob, CronJob, CronRunWithArtifacts, RunLogEntry } from "../../entities/cron/types";
import {
  CRON_STATUS_LABEL,
  cardScheduleLabel,
  cardStatusText,
  deriveJobStatus,
} from "../../entities/cron/types";
import { navigate } from "../../app/routing";
import { useWebStore } from "../../app/store";
import { ApiError } from "../../shared/lib/io";
import { DropdownSelect, type DropdownSelectChangeDetail } from "../../shared/ui-kit/DropdownSelect";
import { CronForm, buildJob, defaultDraft, draftFromJob, type CronDraft } from "./components/CronForm";
import { CronRunFiles } from "./components/CronRunFiles";
import {
  CronAlarmIcon,
  CronClockIcon,
  CronCloseIcon,
  CronCommentIcon,
  CronDescribeLineIcon,
  CronFaultDeleteIcon,
  CronFaultEditIcon,
  CronFaultRunIcon,
  CronFaultStopIcon,
  CronFaultCloseIcon,
  CronFileIcon,
  CronMessageLineIcon,
  CronPlusIcon,
  CronRefreshIcon,
  CronSearchIcon,
  CronTestRunIcon,
  CronAiReportIcon,
  CronCircleIcon,
} from "./components/cronIcons";
import { CRON_TEMPLATES, buildTemplateDraft, findCronTemplate } from "./cronTemplates";
import { RichSegments } from "../../features/conversation/RichSegments";
import chatPicImg from "../../assets/cron/chat-pic.png";
import formPicImg from "../../assets/cron/form-pic.png";
import emptyChatImg from "../../assets/cron/empty-chat.png";
import "./cron.css";

type CronFilter = "all" | "executing" | "enabled" | "disabled" | "invalid";
type JobsSortBy = "createdAtMs" | "nextRunAtMs" | "lastRunAtMs" | "name";
type StatusFilter = "all" | "ok" | "error";

const SORT_OPTIONS: Array<{ value: JobsSortBy; label: string }> = [
  { value: "createdAtMs", label: "创建时间" },
  { value: "nextRunAtMs", label: "下次执行时间" },
  { value: "lastRunAtMs", label: "最近执行时间" },
  { value: "name", label: "任务名称" },
];

const RUN_POLL_INTERVAL_MS = 2000;
const RUN_POLL_MAX_MS = 5 * 60_000;
const TOP_TIP_DURATION_MS = 3000;
const TEST_RUN_BUSY_TIP = "测试运行未执行：任务正在运行中";

interface TestRunRequest {
  timer?: number;
}

function runResultLabel(entry: RunLogEntry): string {
  if (entry.status === "error") return "执行失败";
  if (entry.status === "skipped") return "已跳过";
  if (entry.monitorStatus === "hit") return "已触发监控条件";
  if (entry.monitorStatus === "miss") return "未触发监控条件";
  if (entry.monitorStatus === "unknown") return "无法判断是否触发";
  return "执行完成";
}

function cronActionError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 404) return "任务已不存在。";
    const body = error.body;
    if (body && typeof body === "object" && "error" in body && typeof body.error === "string") {
      return body.error;
    }
  }
  return error instanceof Error ? error.message : String(error);
}

function formatGenerationTime(ms: number): string {
  const date = new Date(ms);
  const now = new Date();
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  if (date.toDateString() === now.toDateString()) return `今天 ${hh}:${mm}`;
  const yesterday = new Date(now.getTime() - 86400000);
  if (date.toDateString() === yesterday.toDateString()) return `昨天 ${hh}:${mm}`;
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${month}-${day} ${hh}:${mm}`;
}

function formatDuration(ms?: number): string {
  if (ms == null) return "";
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function channelLabel(raw: string): string {
  const v = (raw ?? "").trim().toLowerCase();
  if (v === "wecom" || v === "qywx" || v === "wecom-app" || v === "wecom_app") return "企业微信";
  if (v === "weixin" || v === "openclaw-weixin" || v === "wechat" || v === "wx") return "微信";
  if (v === "feishu" || v === "lark") return "飞书";
  if (v === "dingtalk" || v === "ding" || v === "dd") return "钉钉";
  if (v === "email") return "邮箱";
  if (v === "webhook") return "webhook";
  return "";
}

function deliveryText(job: CronJob): string {
  const d = job.delivery as
    | { mode?: string; channel?: string; to?: string; targets?: Array<{ channel: string; to?: string }> }
    | undefined;
  if (!d || d.mode === "none" || !d.mode) return "未配置";
  if (d.mode === "webhook") return d.to ? `webhook（${d.to}）` : "webhook";
  if (d.mode !== "announce") {
    const single = channelLabel(d.mode ?? "") || channelLabel(d.channel ?? "");
    if (single) return `announce（${single}）`;
    return "announce（本期无通道，仅记日志）";
  }
  const labels: string[] = [];
  if (Array.isArray(d.targets)) {
    for (const t of d.targets) {
      if (!t || !t.channel) continue;
      if (t.channel.trim().toLowerCase() === "webhook" && t.to?.trim()) {
        const w = `webhook（${t.to.trim()}）`;
        if (!labels.includes(w)) labels.push(w);
        continue;
      }
      const l = channelLabel(t.channel);
      if (l && !labels.includes(l)) labels.push(l);
    }
  }
  if (labels.length === 0 && d.channel) {
    const l = channelLabel(d.channel);
    if (l) labels.push(l);
  }
  if (labels.length === 0) return "announce（本期无通道，仅记日志）";
  return `announce（${labels.join("/")}）`;
}

function validRangeText(job: CronJob): string {
  if (!job.validFrom && !job.validTo) return "始终生效";
  return `${job.validFrom ?? "—"} ~ ${job.validTo ?? "长期"}`;
}

function CopyButton(props: { text: string }): React.JSX.Element {
  const [done, setDone] = useState(false);
  return (
    <button
      type="button"
      className="cron-open-output-modal__btn cron-open-output-modal__btn--ghost"
      onClick={() => {
        void navigator.clipboard
          ?.writeText(props.text)
          .then(() => {
            setDone(true);
            setTimeout(() => setDone(false), 1500);
          })
          .catch(() => undefined);
      }}
    >
      {done ? "已复制" : "复制"}
    </button>
  );
}

// 对话创建预填骨架（对源 cron-manage.ts CHAT_CREATE_PREFILL_BASE：推送渠道未接先用基础版）。
export const CHAT_CREATE_PREFILL_BASE = `创建一个定时任务，我的要求如下：
任务目标：
任务规则：
执行频率：
输出规则：`;

export function CronPage(): React.JSX.Element {
  const [searchParams, setSearchParams] = useSearchParams();
  const handledRouteSearch = useRef<URLSearchParams | null>(null);
  const [jobs, setJobs] = useState<CronJob[]>([]);
  const jobsRequestId = useRef(0);
  const [loading, setLoading] = useState(true);
  /** 仅表示「列表本身加载失败」——绝不用于运行/保存失败，否则列表会被整页顶掉。 */
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  /** 运行/保存/删除等操作级错误：渲染成可关闭的提示条，不影响列表展示。 */
  const [actionError, setActionError] = useState("");
  const [testingIds, setTestingIds] = useState<string[]>([]);
  const activeTestRuns = useRef(new Map<string, TestRunRequest>());
  const [topTip, setTopTip] = useState<{ text: string } | null>(null);
  const tipRequestId = useRef(0);
  const [filter, setFilter] = useState<CronFilter>("all");
  const [sort, setSort] = useState<JobsSortBy>("createdAtMs");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detailJobId, setDetailJobId] = useState<string | null>(null);
  const detailJobIdRef = useRef<string | null>(null);
  const timelineRequestId = useRef(0);
  const [timeline, setTimeline] = useState<CronRunWithArtifacts[]>([]);
  const [timelineLoading, setTimelineLoading] = useState(false);
  const [timelineFilter, setTimelineFilter] = useState<StatusFilter>("all");
  const [timelineLimit, setTimelineLimit] = useState(50);
  const [reportedRunningIds, setRunningIds] = useState<string[]>([]);
  const [latestRuns, setLatestRuns] = useState<Record<string, CronRunWithArtifacts | null>>({});
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [templateVisible, setTemplateVisible] = useState(true);
  const templateCarouselRef = useRef<HTMLDivElement | null>(null);
  const [canTemplatePrev, setCanTemplatePrev] = useState(false);
  const [canTemplateNext, setCanTemplateNext] = useState(false);
  const [formOpen, setFormOpen] = useState(false);
  const [editingJob, setEditingJob] = useState<CronJob | null>(null);
  const [formPreset, setFormPreset] = useState<Partial<CronDraft> | null>(null);
  const [deletingJob, setDeletingJob] = useState<CronJob | null>(null);
  const [previewEntry, setPreviewEntry] = useState<RunLogEntry | null>(null);
  const [previewJobId, setPreviewJobId] = useState<string>("");
  const { currentWorkspaceId } = useWebStore();
  const runningIds = useMemo(() => Array.from(new Set([
    ...reportedRunningIds,
    ...testingIds,
  ])), [reportedRunningIds, testingIds]);

  // 默认工作空间 = 当前工作空间 cwd，无则取列表首个（无“默认”空选项，必选其一）。
  const currentCwd = useMemo(() => {
    const hit = workspaces.find((w) => w.id === currentWorkspaceId);
    return hit?.cwd ?? workspaces[0]?.cwd ?? null;
  }, [workspaces, currentWorkspaceId]);

  const reload = useCallback(async () => {
    const requestId = ++jobsRequestId.current;
    try {
      const [list, status] = await Promise.all([fetchCronJobs(), fetchCronStatus()]);
      if (requestId !== jobsRequestId.current) return;
      setJobs(list);
      setRunningIds(status.running ?? []);
      setError("");
      const previews = await Promise.all(
        list.map((j) =>
          fetchCronRunsWithArtifacts(j.id, 1)
            .then((r) => ({ id: j.id, entry: r[0] ?? null }))
            .catch(() => ({ id: j.id, entry: null })),
        ),
      );
      if (requestId !== jobsRequestId.current) return;
      setLatestRuns(Object.fromEntries(previews.map(({ id, entry }) => [id, entry])));
    } catch (e) {
      // 只有「列表本身拿不到」才整页报错；运行/保存失败走 actionError 提示条。
      if (requestId === jobsRequestId.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (requestId === jobsRequestId.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    void listWorkspaces()
      .then(setWorkspaces)
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    const active = activeTestRuns.current;
    return () => {
      for (const request of active.values()) window.clearTimeout(request.timer);
      active.clear();
      jobsRequestId.current += 1;
      timelineRequestId.current += 1;
    };
  }, []);

  useEffect(() => {
    if (!topTip) return;
    const timer = window.setTimeout(() => setTopTip(null), TOP_TIP_DURATION_MS);
    return () => window.clearTimeout(timer);
  }, [topTip]);

  // 通过对话创建（对源 onCreateViaChat：跳 home 默认视图并预填四要素骨架，光标落任务目标后）。
  const handleCreateViaChat = useCallback(() => {
    const st = useWebStore.getState();
    st.setPendingExpert(null);
    st.setPendingSkill(null);
    st.setPendingHomeText({ text: CHAT_CREATE_PREFILL_BASE, cursorAfter: "任务目标：" });
    navigate("home");
  }, []);

  const updateLatestRun = useCallback((entry: CronRunWithArtifacts) => {
    setLatestRuns((prev) =>
      (prev[entry.jobId]?.runAtMs ?? 0) > entry.runAtMs ? prev : { ...prev, [entry.jobId]: entry },
    );
  }, []);

  const loadTimeline = useCallback(async (jobId: string) => {
    const requestId = ++timelineRequestId.current;
    const isCurrent = () => detailJobIdRef.current === jobId && requestId === timelineRequestId.current;
    setTimelineLoading(true);
    try {
      const entries = await fetchCronRunsWithArtifacts(jobId, 200);
      if (!isCurrent()) return;
      setTimeline(entries);
      // 任务可能在列表打开后才完成，卡片和详情应展示同一次执行的文件。
      if (entries[0]) updateLatestRun(entries[0]);
    } catch {
      if (isCurrent()) setTimeline([]);
    } finally {
      if (isCurrent()) setTimelineLoading(false);
    }
  }, [updateLatestRun]);

  const openDetail = useCallback((jobId: string) => {
    detailJobIdRef.current = jobId;
    setDetailJobId(jobId);
    setTimeline([]);
    setTimelineLimit(50);
    setTimelineFilter("all");
    void loadTimeline(jobId);
  }, [loadTimeline]);

  function closeDetail(): void {
    detailJobIdRef.current = null;
    setDetailJobId(null);
  }

  useEffect(() => {
    if (handledRouteSearch.current === searchParams) return;
    const requestedJob = searchParams.get("jobId");
    const requestedTemplate = searchParams.get("template") ?? searchParams.get("value");
    if (requestedJob === null && requestedTemplate === null) return;
    if (requestedJob && (loading || error)) return;
    handledRouteSearch.current = searchParams;

    if (requestedJob) {
      if (jobs.some((job) => job.id === requestedJob)) openDetail(requestedJob);
    } else if (requestedTemplate) {
      const card = findCronTemplate(requestedTemplate.trim());
      if (card) {
        setEditingJob(null);
        setFormPreset(buildTemplateDraft(card));
        setFormOpen(true);
      }
    }

    // 用 replace 消费入口参数，浏览器返回键直接回到首页。
    const remaining = new URLSearchParams(searchParams);
    remaining.delete("jobId");
    remaining.delete("template");
    remaining.delete("value");
    if (requestedTemplate !== null) remaining.delete("title");
    setSearchParams(remaining, { replace: true });
  }, [error, jobs, loading, openDetail, searchParams, setSearchParams]);

  const filtered = useMemo(() => {
    const now = Date.now();
    let list = jobs;
    // 筛选项与徽标同口径（deriveJobStatus），不再单看 enabled。
    if (filter === "executing") list = list.filter((j) => deriveJobStatus(j, runningIds, now) === "executing");
    else if (filter === "enabled") list = list.filter((j) => deriveJobStatus(j, runningIds, now) === "enabled");
    else if (filter === "disabled") list = list.filter((j) => deriveJobStatus(j, runningIds, now) === "paused");
    else if (filter === "invalid") list = list.filter((j) => deriveJobStatus(j, runningIds, now) === "invalid");
    const q = search.trim().toLowerCase();
    if (q) {
      list = list.filter((j) => {
        const prompt = j.payload.kind === "agentTurn" ? j.payload.message : "";
        return j.name.toLowerCase().includes(q) || prompt.toLowerCase().includes(q);
      });
    }
    return [...list].sort((a, b) => {
      switch (sort) {
        case "name":
          return a.name.localeCompare(b.name, "zh-Hans-CN");
        case "createdAtMs":
          return b.createdAtMs - a.createdAtMs;
        case "nextRunAtMs": {
          const x = a.state?.nextRunAtMs ?? 0;
          const y = b.state?.nextRunAtMs ?? 0;
          return y - x;
        }
        case "lastRunAtMs": {
          const x = a.state?.lastRunAtMs ?? 0;
          const y = b.state?.lastRunAtMs ?? 0;
          return y - x;
        }
        default:
          return 0;
      }
    });
  }, [jobs, filter, search, sort, runningIds]);

  const detailJob = detailJobId ? (jobs.find((j) => j.id === detailJobId) ?? null) : null;

  const timelineVisible = useMemo(() => {
    const list = timelineFilter === "all" ? timeline : timeline.filter((e) => e.status === timelineFilter);
    return list.slice(0, timelineLimit);
  }, [timeline, timelineFilter, timelineLimit]);

  async function handleToggle(job: CronJob): Promise<void> {
    setBusy(true);
    setActionError("");
    try {
      await updateCronJob(job.id, { enabled: !job.enabled });
      await reload();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleTestRun(jobId: string): Promise<void> {
    const requestId = ++tipRequestId.current;
    const showTip = (text: string) => {
      if (requestId === tipRequestId.current) setTopTip({ text });
    };
    if (activeTestRuns.current.has(jobId)) {
      showTip(TEST_RUN_BUSY_TIP);
      return;
    }
    const request: TestRunRequest = {};
    activeTestRuns.current.set(jobId, request);
    try {
      const acceptance = await runCronJob(jobId);
      if (!acceptance?.accepted || !acceptance.runId) {
        throw new Error("服务端未返回本次测试的运行编号。");
      }
      if (activeTestRuns.current.get(jobId) === request) {
        showTip("已提交运行测试");
        pollTestRun(jobId, acceptance.runId, request);
      }
    } catch (e) {
      if (activeTestRuns.current.get(jobId) !== request) return;
      activeTestRuns.current.delete(jobId);
      showTip(e instanceof ApiError && e.status === 409 ? TEST_RUN_BUSY_TIP : `测试运行未执行：${cronActionError(e)}`);
    }
  }

  function pollTestRun(jobId: string, runId: string, request: TestRunRequest): void {
    const deadline = Date.now() + RUN_POLL_MAX_MS;
    setTestingIds((prev) => [...prev, jobId]);
    const check = async () => {
      const entry = await fetchCronRun(jobId, runId).catch(() => null);
      if (activeTestRuns.current.get(jobId) !== request) return;
      if (!entry && Date.now() < deadline) {
        request.timer = window.setTimeout(() => void check(), RUN_POLL_INTERVAL_MS);
        return;
      }
      activeTestRuns.current.delete(jobId);
      setTestingIds((prev) => prev.filter((id) => id !== jobId));
      if (entry) {
        updateLatestRun(entry);
        if (detailJobIdRef.current === jobId) void loadTimeline(jobId);
      }
      const requestId = ++jobsRequestId.current;
      void Promise.all([fetchCronJobs(), fetchCronStatus()]).then(([list, status]) => {
        if (requestId !== jobsRequestId.current) return;
        setJobs(list);
        setRunningIds(status.running ?? []);
        setLoading(false);
      }).catch(() => undefined);
    };
    void check();
  }

  function openEdit(job: CronJob): void {
    setEditingJob(job);
    setFormPreset(null);
    setFormOpen(true);
  }

  function openCreate(preset?: Partial<CronDraft>): void {
    setEditingJob(null);
    setFormPreset(preset ?? null);
    setFormOpen(true);
  }

  async function handleFormSubmit(v: CreateCronJob): Promise<string | null> {
    setBusy(true);
    try {
      if (editingJob) await updateCronJob(editingJob.id, v);
      else await createCronJob(v);
      setFormOpen(false);
      setEditingJob(null);
      setFormPreset(null);
      await reload();
      return null;
    } catch (e) {
      const message = cronActionError(e);
      if (!editingJob && e instanceof ApiError && e.status === 409) {
        tipRequestId.current += 1;
        setTopTip({ text: message });
        return null;
      }
      return message;
    } finally {
      setBusy(false);
    }
  }

  async function confirmDelete(): Promise<void> {
    if (!deletingJob) return;
    setBusy(true);
    setActionError("");
    try {
      await deleteCronJob(deletingJob.id);
      const testRequest = activeTestRuns.current.get(deletingJob.id);
      if (testRequest) {
        window.clearTimeout(testRequest.timer);
        activeTestRuns.current.delete(deletingJob.id);
        setTestingIds((prev) => prev.filter((id) => id !== deletingJob.id));
      }
      if (selectedId === deletingJob.id) setSelectedId(null);
      if (detailJobIdRef.current === deletingJob.id) {
        closeDetail();
        setTimeline([]);
      }
      if (editingJob?.id === deletingJob.id) setEditingJob(null);
      setDeletingJob(null);
      setFormOpen(false);
      await reload();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  function selectCard(jobId: string): void {
    if (selectedId === jobId) {
      setSelectedId(null);
      closeDetail();
      setTimeline([]);
    } else {
      setSelectedId(jobId);
      openDetail(jobId);
    }
  }

  const updateTemplateNav = useCallback(() => {
    const el = templateCarouselRef.current;
    if (!el) return;
    const maxScroll = el.scrollWidth - el.clientWidth;
    setCanTemplatePrev(el.scrollLeft > 4);
    setCanTemplateNext(el.scrollLeft < maxScroll - 4);
  }, []);

  const scrollTemplates = useCallback((dir: 1 | -1) => {
    const el = templateCarouselRef.current;
    if (!el) return;
    el.scrollBy({ left: dir * el.clientWidth * 0.9, behavior: "smooth" });
  }, []);

  useEffect(() => {
    if (!templateVisible) return;
    updateTemplateNav();
    const el = templateCarouselRef.current;
    if (!el) return;
    const onResize = (): void => updateTemplateNav();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [templateVisible, updateTemplateNav]);

  const filterLabel =
    filter === "all"
      ? "全部"
      : filter === "executing"
        ? "执行中"
        : filter === "enabled"
          ? "已启用"
          : filter === "disabled"
            ? "已暂停"
            : "已失效";
  const sortLabel = SORT_OPTIONS.find((o) => o.value === sort)?.label ?? "";

  return (
    <div className="cron-manage">
      <div className="cron-page__test-run-notice" role="status">
        {topTip && <span>{topTip.text}</span>}
      </div>
      <div className="cron-page">
        <div className="cron-page__main">
          <div className="cron-page__template-container">
            <div className="cron-page__template-content">
              <div className="cron-page__header">
                <span className="cron-page__header-content">
                  <span className="cron-page__header-title">选择模板，快速开始</span>
                  <span className="cron-page__template-desc">
                    为您准备了以下常用模板，一键启用，高效开启智能监控
                  </span>
                </span>
                <button
                  type="button"
                  className={`cron-page__template-toggle${templateVisible ? " cron-page__template-toggle--collapsed" : ""}`}
                  onClick={() => setTemplateVisible((v) => !v)}
                >
                  {templateVisible ? "收起模板" : "展开模板"}
                  <svg className="cron-page__template-toggle-icon" xmlns="http://www.w3.org/2000/svg" width="8" height="6" viewBox="0 0 8 6" fill="none">
                    <path d="M6.73178 5.4375H1.00186C0.154025 5.4375 -0.309132 4.44864 0.23364 3.79732L3.0986 0.359365C3.4984 -0.120389 4.23525 -0.120389 4.63504 0.359365L7.5 3.79732C8.04277 4.44864 7.57962 5.4375 6.73178 5.4375Z" fill="#8E9091" />
                  </svg>
                </button>
              </div>
              {templateVisible && (
                <div className="cron-page__template-carousel">
                  <div
                    className="cron-page__template-cards"
                    ref={templateCarouselRef}
                    onScroll={updateTemplateNav}
                  >
                    {CRON_TEMPLATES.map((card) => (
                      <div
                        key={card.value}
                        className="cron-page__template-card"
                        style={card.bg ? { background: card.bg } : undefined}
                      >
                        <div className="cron-page__template-card-body">
                          <div className="cron-page__template-card-content">
                            <div className="cron-page__template-card-info">
                              <h3 className="cron-page__template-card-title">{card.title}</h3>
                              <p className="cron-page__template-card-desc">{card.description}</p>
                              <div className="cron-page__template-card-tags">
                                {card.tags.map((t) => (
                                  <span key={t} className="cron-page__template-tag">{t}</span>
                                ))}
                              </div>
                              <div
                                className="cron-page__template-card-update"
                                role="button"
                                tabIndex={0}
                                onClick={() => openCreate(buildTemplateDraft(card) as Partial<CronDraft>)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") openCreate(buildTemplateDraft(card) as Partial<CronDraft>);
                                }}
                              >
                                使用模板
                              </div>
                            </div>
                            <div className="cron-page__template-card-icon">
                              <img src={card.icon} alt="" />
                            </div>
                          </div>
                        </div>
                      </div>
                    ))}
                  </div>
                  {canTemplatePrev && (
                    <button
                      type="button"
                      className="cron-page__template-nav cron-page__template-nav--prev"
                      aria-label="上一屏"
                      onClick={() => scrollTemplates(-1)}
                    >
                      <svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="none">
                        <path d="M14.6665 2.6665L6.66652 10.6665L14.6665 18.6665" stroke="#1E1F1F" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
                      </svg>
                    </button>
                  )}
                  {canTemplateNext && (
                    <button
                      type="button"
                      className="cron-page__template-nav cron-page__template-nav--next"
                      aria-label="下一屏"
                      onClick={() => scrollTemplates(1)}
                    >
                      <svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="none">
                        <path d="M6.66686 2.6665L14.6669 10.6665L6.66686 18.6665" stroke="#1E1F1F" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
                      </svg>
                    </button>
                  )}
                </div>
              )}
            </div>
          </div>

          <div className="cron-page__header">
            <span className="cron-page__header-title">我的定时任务</span>
            <div className="cron-page__header-controls">
              <div className="cron-page__filter-group">
                <span className="cron-page__filter-label">时间排序</span>
                <DropdownSelect
                  variant="cron-filter"
                  items={SORT_OPTIONS.map((o) => ({ id: o.value, label: o.label }))}
                  value={sort}
                  triggerLabel={sortLabel}
                  searchable={false}
                  panelWidth="136px"
                  hideCheckmark
                  footerLabel=""
                  onChange={(d: DropdownSelectChangeDetail) => setSort(d.value as typeof sort)}
                />
              </div>
              <div className="cron-page__filter-group">
                <span className="cron-page__filter-label">任务状态</span>
                <DropdownSelect
                  variant="cron-filter"
                  items={[
                    { id: "all", label: "全部" },
                    { id: "executing", label: "执行中" },
                    { id: "enabled", label: "已启用" },
                    { id: "disabled", label: "已暂停" },
                    { id: "invalid", label: "已失效" },
                  ]}
                  value={filter}
                  triggerLabel={filterLabel}
                  searchable={false}
                  panelWidth="136px"
                  hideCheckmark
                  footerLabel=""
                  onChange={(d: DropdownSelectChangeDetail) => setFilter(d.value as CronFilter)}
                />
              </div>
              <label className="cron-toolbar__search cron-toolbar__search-right">
                <span className="cron-toolbar__search-icon">
                  <CronSearchIcon />
                </span>
                <input
                  type="search"
                  placeholder="搜索任务名称或提示词"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
              </label>
              <div className="cron-toolbar__create-wrap">
                <DropdownSelect
                  variant="primary"
                  items={[
                    {
                      id: "chat",
                      label: "通过对话创建",
                      icon: { kind: "node", node: <CronMessageLineIcon />, title: "对话" },
                    },
                    {
                      id: "form",
                      label: "通过表单创建",
                      icon: { kind: "node", node: <CronDescribeLineIcon />, title: "表单" },
                    },
                  ]}
                  placeholder="创建"
                  triggerLabel="创建"
                  showSelectedValue={false}
                  triggerIcon={{ kind: "node", node: <CronPlusIcon />, title: "创建" }}
                  searchable={false}
                  panelWidth="162px"
                  hideCheckmark
                  footerLabel=""
                  onChange={(d: DropdownSelectChangeDetail) => {
                    if (d.value === "chat") handleCreateViaChat();
                    else if (d.value === "form") openCreate();
                  }}
                />
              </div>
            </div>
          </div>

          {actionError && (
            <div className="cron-page__action-error" role="alert">
              <span className="cron-page__action-error-text">{actionError}</span>
              <button
                type="button"
                className="cron-page__action-error-close"
                onClick={() => setActionError("")}
                aria-label="关闭提示"
              >
                ×
              </button>
            </div>
          )}

          <div className="cron-page__content">
            <div className="cron-page__list">
              {loading ? (
                <div className="muted">加载中…</div>
              ) : error ? (
                <div className="cron-page__empty-inner">
                  <span className="cron-page__empty-text-group">
                    <span className="cron-page__empty-title">加载失败</span>
                    <span className="cron-page__empty-desc">{error}</span>
                  </span>
                </div>
              ) : filtered.length === 0 ? (
                jobs.length === 0 ? (
                  <div className="cron-page__empty cron-page__empty_list">
                    <div className="cron-page__empty-header">
                      <span className="cron-page__empty-title">快捷创建定时任务</span>
                    </div>
                    <div className="cron-page__empty_list-inner">
                      <div className="cron-page__empty_list-content">
                        <div className="cron-page__empty-options">
                          <div className="cron-page__empty-option">
                            <div className="cron-page__empty-option-icon">
                              <img
                                src={chatPicImg}
                                alt="对话创建"
                                className="cron-page__empty-option-image"
                              />
                            </div>
                            <div className="cron-page__empty-option-content">
                              <div className="cron-page__empty-option-title">对话创建</div>
                              <div className="cron-page__empty-option-desc">
                                在输入框中直接进行对话，小Q会根据您的对话智能创建定时任务
                              </div>
                              <div className="cron-page__empty-option-actions">
                                <button
                                  type="button"
                                  className="cron-page__template-card-update cron-page__empty-btn"
                                  onClick={() => handleCreateViaChat()}
                                >
                                  立即开始
                                </button>
                              </div>
                            </div>
                          </div>
                          <div className="cron-page__empty-option">
                            <div className="cron-page__empty-option-icon">
                              <img
                                src={formPicImg}
                                alt="手动创建"
                                className="cron-page__empty-option-image"
                              />
                            </div>
                            <div className="cron-page__empty-option-content">
                              <div className="cron-page__empty-option-title">手动创建</div>
                              <div className="cron-page__empty-option-desc">
                                进入定时任务页面，点击【创建】手动创建定时任务
                              </div>
                              <div className="cron-page__empty-option-actions">
                                <button
                                  type="button"
                                  className="cron-page__template-card-update cron-page__empty-btn"
                                  onClick={() => openCreate()}
                                >
                                  去创建
                                </button>
                              </div>
                            </div>
                          </div>
                        </div>
                      </div>
                      <div className="cron-page__empty_list-icon">
                        <img
                          src={emptyChatImg}
                          alt="快捷创建定时任务"
                          className="cron-page__empty-image"
                        />
                      </div>
                    </div>
                  </div>
                ) : (
                  <div className="cron-page__empty-inner">
                    <span className="cron-page__empty-text-group">
                      <span className="cron-page__empty-title">没找到匹配的定时任务</span>
                      <span className="cron-page__empty-desc">试试其他关键词</span>
                    </span>
                  </div>
                )
              ) : (
                <div className="cron-card-grid">
                  {filtered.map((job) => (
                    <CronCard
                      key={job.id}
                      job={job}
                      selected={selectedId === job.id}
                      running={runningIds.includes(job.id)}
                      latestRun={latestRuns[job.id] ?? null}
                      busy={busy}
                      onSelect={() => selectCard(job.id)}
                      onEdit={() => openEdit(job)}
                      onToggle={() => void handleToggle(job)}
                      onDelete={() => setDeletingJob(job)}
                      onRevealError={setActionError}
                      onPreview={(entry) => {
                        setPreviewEntry(entry);
                        setPreviewJobId(job.id);
                      }}
                      onOpenDrawer={() => openDetail(job.id)}
                    />
                  ))}
                </div>
              )}
            </div>

            {detailJob && (
              <>
                <div className="cron-detail-drawer__overlay" onClick={closeDetail} />
                <CronDetailDrawer
                  job={detailJob}
                  running={runningIds.includes(detailJob.id)}
                  runCount={timeline.length}
                  entries={timeline}
                  statusFilter={timelineFilter}
                  loading={timelineLoading}
                  hasMore={false}
                  busy={busy}
                  onStatusFilterChange={setTimelineFilter}
                  onLoadMore={() => setTimelineLimit((l) => l + 50)}
                  onClose={closeDetail}
                  onEdit={() => openEdit(detailJob)}
                  onTestRun={() => void handleTestRun(detailJob.id)}
                  onToggle={() => void handleToggle(detailJob)}
                  onDelete={() => setDeletingJob(detailJob)}
                  onPreview={(entry) => {
                    setPreviewEntry(entry);
                    setPreviewJobId(detailJob.id);
                  }}
                />
              </>
            )}
          </div>
        </div>
      </div>

      {formOpen && (
        <div className="cron-modal-overlay" onClick={() => setFormOpen(false)}>
          <div className="cron-modal-panel" onClick={(e) => e.stopPropagation()}>
            <div className="cron-modal-header">
              <span>定时任务</span>
              <button type="button" title="关闭" onClick={() => setFormOpen(false)}>
                <CronCloseIcon />
              </button>
            </div>
            <div className="cron-modal-body">
              <CronForm
                initial={editingJob}
                preset={formPreset}
                busy={busy}
                workspaces={workspaces}
                currentCwd={currentCwd}
                onSubmit={handleFormSubmit}
                onClose={() => setFormOpen(false)}
                onTestRun={editingJob ? () => void handleTestRun(editingJob.id) : undefined}
              />
            </div>
          </div>
        </div>
      )}

      {deletingJob && (
        <div className="cron-delete-confirm__overlay" onClick={() => setDeletingJob(null)}>
          <div
            className="cron-delete-confirm__dialog"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="cron-delete-confirm__title">是否确认删除该定时任务？</div>
            <div className="cron-delete-confirm__desc">
              删除后定时任务不可恢复，已生成的对话和产物文件保留在工作空间中。
            </div>
            <div className="cron-delete-confirm__actions">
              <button
                type="button"
                className="cron-delete-confirm__cancel"
                onClick={() => setDeletingJob(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="cron-delete-confirm__confirm"
                disabled={busy}
                onClick={() => void confirmDelete()}
              >
                确认删除
              </button>
            </div>
          </div>
        </div>
      )}

      {previewEntry && (
        <div className="cron-open-output-modal__overlay" onClick={() => setPreviewEntry(null)}>
          <div
            className="cron-open-output-modal__dialog"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="cron-open-output-modal__header">
              <div className="cron-open-output-modal__top-row">
                <span className="cron-open-output-modal__file-icon">
                  <CronCommentIcon />
                </span>
                <span className="cron-open-output-modal__filename" title="对话结果">
                  对话结果
                </span>
                <button
                  className="cron-open-output-modal__close-btn"
                  type="button"
                  title="关闭"
                  onClick={() => setPreviewEntry(null)}
                >
                  <CronCloseIcon />
                </button>
              </div>
              <div className="cron-open-output-modal__meta">
                {`生成于 ${formatGenerationTime(previewEntry.runAtMs)} · 本地存储`}
              </div>
              <div className="cron-open-output-modal__actions">
                <div className="cron-open-output-modal__action-group">
                  <CopyButton text={previewEntry.outputText ?? previewEntry.summary ?? ""} />
                </div>
              </div>
            </div>
            <div className="cron-open-output-modal__divider" />
            <div className="cron-open-output-modal__body">
              <div className="chat-text cron-open-output-modal__markdown" style={{ whiteSpace: "pre-wrap" }}>
                {previewEntry.outputText ?? previewEntry.summary ?? previewEntry.error ?? "无内容"}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function CronCard(props: {
  job: CronJob;
  selected: boolean;
  running: boolean;
  latestRun: CronRunWithArtifacts | null;
  busy: boolean;
  onSelect: () => void;
  onEdit: () => void;
  onToggle: () => void;
  onDelete: () => void;
  onRevealError: (message: string) => void;
  onPreview: (entry: RunLogEntry) => void;
  onOpenDrawer: () => void;
}): React.JSX.Element {
  const { job } = props;
  const now = Date.now();
  // 徽标/倒计时与筛选、抽屉同口径（唯一真源 deriveJobStatus）：
  // 只有真在跑才「执行中」，enabled 只表示「已启用」。
  const status = deriveJobStatus(job, props.running ? [job.id] : [], now);
  const variant =
    status === "invalid" || status === "completed"
      ? "invalid"
      : status === "executing"
        ? "executing"
        : status === "paused"
          ? "stopped"
          : "running";
  const desc =
    job.payload.kind === "systemEvent"
      ? job.payload.text || job.description
      : job.payload.message || job.description;
  const preview = props.latestRun;

  return (
    <div
      className={props.selected ? "cron-card cron-card--selected" : "cron-card"}
      role="option"
      tabIndex={0}
      aria-selected={props.selected}
      onClick={props.onSelect}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget) return;
        if (e.key === "Enter" || e.key === " ") props.onSelect();
      }}
    >
      <div className="cron-card__body">
        <div className="cron-card__title-row">
          <span className="cron-card__icon-box">
            <CronClockIcon />
          </span>
          <span className="cron-card__title" title={job.name}>
            {job.name}
          </span>
          <span className={`cron-card__status cron-card__status--${variant}`}>
            <span className={`cron-card__status-icon ${variant}`} />
            {CRON_STATUS_LABEL[status]}
          </span>
        </div>
        <div className="cron-card__desc">{desc ?? ""}</div>
        {preview == null ? (
          <div className="cron-card__preview cron-card__preview--empty">暂无执行结果</div>
        ) : preview.artifacts?.length ? (
          <div className="cron-card__preview">
            <CronRunFiles
              key={preview.runId ?? preview.runAtMs}
              run={preview}
              limit={1}
              onRevealError={props.onRevealError}
            />
            {preview.artifacts.length > 1 && (
              <button
                type="button"
                className="cron-card__preview-more"
                aria-label={`查看全部 ${preview.artifacts.length} 个文件`}
                title={preview.artifacts.map((file) => file.name).join("\n")}
                onClick={(event) => {
                  event.stopPropagation();
                  props.onOpenDrawer();
                }}
              >
                +{preview.artifacts.length - 1}
              </button>
            )}
            {preview.status === "error" ? (
              <span className="cron-card__preview-failed" title={preview.error}>执行失败</span>
            ) : (
              <span className="cron-card__preview-time">{formatGenerationTime(preview.runAtMs)}</span>
            )}
          </div>
        ) : preview.status === "error" ? (
          <div className="cron-card__preview cron-card__preview--error">
            <CronFaultCloseIcon />
            <span>{preview.error ?? "执行失败"}</span>
          </div>
        ) : (
          <div className="cron-card__preview">
            <CronCommentIcon />
            <a
              className="cron-card__preview-link"
              href="#"
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                props.onPreview(preview);
              }}
            >
              {preview.outputText ?? preview.summary ?? "对话结果"}
            </a>
            <span className="cron-card__preview-time">{formatGenerationTime(preview.runAtMs)}</span>
          </div>
        )}
      </div>
      <div className="cron-card__divider">
        <div className="cron-card__divider-line" />
      </div>
      <div className="cron-card__footer">
        <div className="cron-card__schedule">
          <span className="cron-card__alarm">
            <CronAlarmIcon />
          </span>
          <span className="cron-card__schedule-text">{cardScheduleLabel(job)}</span>
        </div>
        <div className="cron-card__countdown">{cardStatusText(job, now)}</div>
      </div>
      <div className="cron-card__hover-actions">
        <span
          className="cron-card__hover-btn cron-card__hover-btn--edit"
          onClick={(e) => {
            e.stopPropagation();
            props.onEdit();
          }}
        >
          <CronFaultEditIcon />
          <span>编辑</span>
        </span>
        {status !== "invalid" && (
          <span
            className="cron-card__hover-btn cron-card__hover-btn--toggle"
            onClick={(e) => {
              e.stopPropagation();
              props.onToggle();
            }}
          >
            {job.enabled ? <CronFaultStopIcon /> : <CronFaultRunIcon />}
            <span>{job.enabled ? "暂停" : "恢复"}</span>
          </span>
        )}
        <span
          className="cron-card__hover-btn cron-card__hover-btn--delete"
          onClick={(e) => {
            e.stopPropagation();
            props.onDelete();
          }}
        >
          <CronFaultDeleteIcon />
          <span>删除</span>
        </span>
      </div>
    </div>
  );
}

function CronDetailDrawer(props: {
  job: CronJob;
  /** 是否真在执行（来自 /api/cron/status.running），决定「执行中」徽标。 */
  running: boolean;
  runCount: number;
  entries: CronRunWithArtifacts[];
  statusFilter: StatusFilter;
  loading: boolean;
  hasMore: boolean;
  busy: boolean;
  onStatusFilterChange: (f: StatusFilter) => void;
  onLoadMore: () => void;
  onClose: () => void;
  onEdit: () => void;
  onTestRun: () => void;
  onToggle: () => void;
  onDelete: () => void;
  onPreview: (entry: RunLogEntry) => void;
}): React.JSX.Element {
  const { job } = props;
  const now = Date.now();
  // 与卡片/筛选同口径：抽屉也区分「执行中」和「已启用」。
  const status = deriveJobStatus(job, props.running ? [job.id] : [], now);
  const statusVariant: "invalid" | "paused" | "running" | "executing" =
    status === "invalid" || status === "completed"
      ? "invalid"
      : status === "executing"
        ? "executing"
        : status === "paused"
          ? "paused"
          : "running";
  const statusText = CRON_STATUS_LABEL[status];
  const statusColor =
    statusVariant === "invalid"
      ? "#8E9091"
      : statusVariant === "paused"
        ? "#f53f3f"
        : "#0080FF";
  const statusBorderColor =
    statusVariant === "invalid"
      ? "#E6E8EB"
      : statusVariant === "paused"
        ? "#FDC5C5"
        : "#ADD6FF";
  const brief = cardScheduleLabel(job);
  const countdown = cardStatusText(job, now, props.running ? [job.id] : []);
  const metaLine = [brief, countdown, props.runCount > 0 ? `已执行 ${props.runCount} 次` : "暂未执行"]
    .filter((p) => p.length > 0)
    .join(" · ");
  const executionModel =
    job.payload.kind === "agentTurn" ? (job.payload.model ?? "自动选择") : "自动选择";
  const workspace = job.cwd ?? "默认工作空间";
  const validRange =
    !job.validFrom && !job.validTo ? "始终生效" : `${job.validFrom ?? "—"} ~ ${job.validTo ?? "长期"}`;
  const prompt =
    job.payload.kind === "agentTurn"
      ? (job.payload.message ?? "")
      : job.payload.kind === "systemEvent"
        ? (job.payload.text ?? "")
        : "";
  const pushText = deliveryText(job);

  const filtered =
    props.statusFilter === "all" ? props.entries : props.entries.filter((e) => e.status === props.statusFilter);

  return (
    <div className="cron-detail-drawer">
      <div className="cron-detail-drawer__header-section">
        <div className="cron-detail-header">
          <div className="cron-detail-header__top">
            <div className="cron-detail-header__icon">
              <CronAiReportIcon />
            </div>
            <div className="cron-detail-header__title" title={job.name}>
              {job.name}
            </div>
            <div
              className={`cron-detail-header__status cron-detail-header__status--${statusVariant === "paused" ? "paused" : statusVariant}`}
              style={{ color: statusColor, borderColor: statusBorderColor }}
            >
              {statusText}
            </div>
            <div className="cron-detail-header__actions">
              <button type="button" className="cron-detail-header__action-btn" title="编辑" onClick={props.onEdit}>
                <CronFaultEditIcon />
              </button>
              <button
                type="button"
                className="cron-detail-header__action-btn"
                title="测试运行"
                onClick={props.onTestRun}
              >
                <CronTestRunIcon />
              </button>
              {status !== "invalid" && status !== "completed" && (
                <button
                  type="button"
                  className="cron-detail-header__action-btn"
                  title={status === "paused" ? "恢复" : "暂停"}
                  disabled={status === "executing" || props.busy}
                  onClick={props.onToggle}
                >
                  {status === "paused" ? <CronFaultRunIcon /> : <CronFaultStopIcon />}
                </button>
              )}
              <button
                type="button"
                className="cron-detail-header__action-btn cron-detail-header__action-btn--delete"
                title="删除"
                onClick={props.onDelete}
              >
                <CronFaultDeleteIcon />
              </button>
              <button
                type="button"
                className="cron-detail-header__action-btn cron-detail-header__action-btn--close"
                title="关闭"
                onClick={props.onClose}
              >
                <CronCloseIcon />
              </button>
            </div>
          </div>
          <div className="cron-detail-header__meta">{metaLine}</div>
          <div className="cron-detail-header__divider-line" />
          <div className="cron-detail-header__attrs-container">
            <div className="cron-detail-header__attrs">
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">执行频率</span>
                <span className="cron-detail-header__attr-value">
                  {brief}
                  {job.schedule.tradingDayOnly === true && job.schedule.kind !== "at" ? "（仅交易日）" : ""}
                </span>
              </div>
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">执行模型</span>
                <span className="cron-detail-header__attr-value">{executionModel}</span>
              </div>
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">工作空间</span>
                <span className="cron-detail-header__attr-value">{workspace}</span>
              </div>
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">生效日期</span>
                <span className="cron-detail-header__attr-value">{validRange}</span>
              </div>
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">推送方式</span>
                <span className="cron-detail-header__attr-value">{pushText}</span>
              </div>
              <div className="cron-detail-header__attr-row">
                <span className="cron-detail-header__attr-label">提示词</span>
                <div className="cron-detail-header__prompt">
                  {prompt.trim() ? <RichSegments raw={prompt} /> : "—"}
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
      <div className="cron-detail-drawer__body-section">
        <div className="cron-detail-timeline">
          <div className="cron-detail-timeline__header">
            <span className="cron-detail-timeline__title">运行日志</span>
            <span className="cron-detail-timeline__count">共 {props.entries.length} 条</span>
            <div className="cron-detail-timeline__filter">
              {(
                [
                  ["all", "全部"],
                  ["ok", "成功"],
                  ["error", "失败"],
                ] as Array<[StatusFilter, string]>
              ).map(([v, label]) => (
                <button
                  key={v}
                  type="button"
                  className={
                    props.statusFilter === v
                      ? "cron-detail-timeline__filter-btn cron-detail-timeline__filter-btn--active"
                      : "cron-detail-timeline__filter-btn"
                  }
                  onClick={() => props.onStatusFilterChange(v)}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          <div className="cron-detail-timeline__body">
            {props.loading && filtered.length === 0 ? (
              <div className="cron-detail-timeline__loading">加载中...</div>
            ) : filtered.length === 0 ? (
              <div className="cron-detail-timeline__empty">暂无运行记录</div>
            ) : (
              filtered.map((entry, i) => (
                <TimelineNode
                  key={entry.runId ?? entry.runAtMs}
                  entry={entry}
                  isLast={i === filtered.length - 1}
                  jobId={job.id}
                  onPreview={() => props.onPreview(entry)}
                />
              ))
            )}
            {props.loading && filtered.length > 0 && (
              <div className="cron-detail-timeline__more-loading">加载中...</div>
            )}
            {!props.loading && props.hasMore && filtered.length > 0 && (
              <div className="row" style={{ marginTop: 8 }}>
                <button type="button" className="btn" onClick={props.onLoadMore}>
                  加载更多
                </button>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function TimelineNode(props: {
  entry: CronRunWithArtifacts;
  isLast: boolean;
  jobId: string;
  onPreview: () => void;
}): React.JSX.Element {
  const { entry } = props;
  const failed = entry.status === "error";
  const store = useWebStore();
  const timeText = formatGenerationTime(entry.runAtMs);
  const durationText = entry.durationMs ? `耗时 ${formatDuration(entry.durationMs)}` : "";
  const text = entry.outputText?.trim() || entry.summary?.trim() || entry.error?.trim();

  return (
    <div className="cron-detail-timeline__node">
      <div className="cron-detail-timeline__rail">
        <div
          className={
            failed
              ? "cron-detail-timeline__dot cron-detail-timeline__dot--failed"
              : "cron-detail-timeline__dot cron-detail-timeline__dot--success"
          }
        >
          <CronCircleIcon />
        </div>
        {!props.isLast && <div className="cron-detail-timeline__line" />}
      </div>
      <div className="cron-detail-timeline__content">
        <div className="cron-detail-timeline__meta">
          <span
            className={
              failed
                ? "cron-detail-timeline__status-tag cron-detail-timeline__status-tag--error"
                : "cron-detail-timeline__status-tag cron-detail-timeline__status-tag--ok"
            }
          >
            {entry.status === "ok" && !entry.monitorStatus ? "成功" : runResultLabel(entry)}
          </span>
          {entry.trigger === "test" && <span className="cron-detail-timeline__meta-text">测试运行</span>}
          <span className="cron-detail-timeline__meta-text">{timeText}</span>
          {durationText ? <span className="cron-detail-timeline__meta-text">{durationText}</span> : null}
        </div>
        {entry.artifacts?.length ? (
          <div className="cron-detail-timeline__output-row">
            <CronRunFiles run={entry} />
          </div>
        ) : failed ? (
          <div className="cron-detail-timeline__output-row">
            <div className="cron-detail-timeline__output-card cron-detail-timeline__output-card--failed">
              <CronFaultCloseIcon />
              <span>{entry.error ?? "执行失败"}</span>
            </div>
          </div>
        ) : text ? (
          <div className="cron-detail-timeline__output-row">
            <div
              className="cron-detail-timeline__output-card cron-detail-timeline__output-card--text"
              role="button"
              tabIndex={0}
              onClick={props.onPreview}
              onKeyDown={(e) => {
                if (e.key === "Enter") props.onPreview();
              }}
            >
              <CronCommentIcon />
              <span className="cron-detail-timeline__output-text">{text.slice(0, 200)}</span>
            </div>
          </div>
        ) : null}
        {entry.sessionId && (
          <div className="cron-detail-timeline__push-row">
            <button
              type="button"
              className="cron-detail-timeline__push-link"
              onClick={() => {
                store.setActiveThreadId(entry.sessionId ?? null);
                navigate("chat");
              }}
            >
              打开对话
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
