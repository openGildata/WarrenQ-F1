// B/C tool display mapping (frontend title only, no protocol change).
// A区(JY 13 个 + JY-Compute 数据计算)；B区 Core 原生 + C区扩展命名空间工具新增于此。
// Backend truth:
// - Core tools: `codex-rs/core/src/tools/handlers/*_spec.rs` + `spec_plan.rs`
// - Ext tools: `codex-rs/ext/memories|goal|web-search|image-generation`
// - Wire shapes: `codex-rs/app-server-protocol/src/protocol/v2/item.rs` (ThreadItem)
//   + generated TS `web/ui/src/codex-protocol/v2/ThreadItem.ts` (只读，不手写)。

/** Chinese card title by lower-cased tool name. */
const JY_TOOL_TITLES: Record<string, string> = {
  "jy-financialresearchreport": "研报查询",
  "jy-announcementdata": "公告查询",
  "jy-news": "资讯查询",
  "jy-websearch": "联网搜索",
  "jy-macroindustrydata": "宏观经济数据",
  "jy-finquery": "金融问数",
  "jy-financedataapi": "金融数据",
  "jy-fundmultiplefactorfilter": "智能选基",
  "jy-stockmultiplefactorfilter": "智能选股",
  "jy-fundmanagermultiplefactorfilter": "智能选基金经理",
  "jy-bondmultiplefactorfilter": "智能选债",
  "jy-indexmultiplefactorfilter": "智能选指数",
  "jy-icenterprisedataquery": "工商数据",
  "jy-compute": "数据计算",
};

/** Case-insensitive lookup; returns undefined when the tool is not a known JY tool. */
export function getJyCardTitle(tool: unknown): string | undefined {
  if (typeof tool !== "string") return undefined;
  const key = tool.trim().toLowerCase();
  if (!key) return undefined;
  return JY_TOOL_TITLES[key];
}

/** Namespace check for JY dynamic tools (protocol sends `namespace: "jy"`). */
export function isJyNamespace(namespace: unknown): boolean {
  return typeof namespace === "string" && namespace.trim().toLowerCase() === "jy";
}

function asQueryText(v: unknown): string {
  if (typeof v !== "string") return "";
  const t = v.trim();
  return t ? t : "";
}

/**
 * Summary text for the card subtitle.
 * Backend truth is `args.query` (`codex-rs/ext/jy-financial-data/src/tool.rs`);
 * spec-table aliases (`input-query` / `input-q` / `q`) are accepted as fallback.
 */
export function getJyQueryText(args: Record<string, unknown>): string {
  return (
    asQueryText(args.query) ||
    asQueryText(args["input-query"]) ||
    asQueryText(args["input-q"]) ||
    asQueryText(args["inputQuery"]) ||
    asQueryText(args["inputQ"]) ||
    asQueryText(args.q) ||
    ""
  );
}

// ---------------------------------------------------------------------------
// B区：Core 原生函数工具（`FunctionCallOutput.name`，大小写不敏感）。
// 源：`core/src/tools/handlers/*_spec.rs` + `spec_plan.rs#add_*`。
// ---------------------------------------------------------------------------

/** B区：Core 函数工具名（小写）→ 中文标题。 */
const CORE_TOOL_TITLES: Record<string, string> = {
  // shell
  exec_command: "命令执行",
  write_stdin: "进程写入",
  // 文件（系统无 read/write/edit 独立函数工具，只有 apply_patch）
  apply_patch: "文件编辑",
  report_artifacts: "任务产出",
  // 问答（表19澄清+表20确认二合一）
  request_user_input: "请求确认",
  request_user_input_async: "请求确认",
  send_user_message_async: "消息发送",
  send_message_to_user_async: "消息发送",
  send_message: "消息发送",
  // 多智能体（表13/28/29 对应）
  spawn_agent: "委派子任务",
  send_input: "子任务输入",
  resume_agent: "恢复子任务",
  wait_agent: "等待子任务",
  wait: "等待子任务",
  list_agents: "会话管理",
  close_agent: "关闭子任务",
  interrupt_agent: "中断子任务",
  followup_task: "子任务跟进",
  // 计划（系统只有 update_plan）
  update_plan: "任务规划",
  // 其他
  view_image: "查看图片",
  tool_search: "工具检索",
  list_mcp_resources: "资源查询",
  list_mcp_resource_templates: "资源查询",
  read_mcp_resource: "资源查询",
  request_permissions: "权限请求",
  request_plugin_install: "插件安装",
  list_available_plugins_to_install: "插件安装",
  web_search: "网络搜索",
  imagegen: "生成图片",
  // goal 扩展落在默认命名空间时也兜住
  create_goal: "目标管理",
  get_goal: "目标管理",
  update_goal: "目标管理",
};

/** B区查表（大小写不敏感），未知返回 undefined 由调用方兜底原名。 */
export function getCoreCardTitle(name: unknown): string | undefined {
  if (typeof name !== "string") return undefined;
  const key = name.trim().toLowerCase();
  if (!key) return undefined;
  return CORE_TOOL_TITLES[key];
}

// ---------------------------------------------------------------------------
// C区：扩展命名空间工具（`dynamicToolCall.namespace.tool`）。
// 源：`ext/memories|goal|web-search|image-generation`。
// ---------------------------------------------------------------------------

/** C区：`namespace.tool`（小写）→ 中文标题。 */
const EXT_TOOL_TITLES: Record<string, string> = {
  "memories.search": "记忆查找",
  "memories.read": "记忆读取",
  "memories.list": "记忆列表",
  "memories.add_ad_hoc_note": "记忆备注",
  "web.run": "网页抓取",
  "image_gen.imagegen": "生成图片",
  // goal 系（若带命名空间透出也兜住）
  "goal.create_goal": "目标管理",
  "goal.get_goal": "目标管理",
  "goal.update_goal": "目标管理",
};

/** C区查表（`namespace.tool` 大小写不敏感），未知返回 undefined。 */
export function getExtCardTitle(namespace: unknown, tool: unknown): string | undefined {
  if (typeof tool !== "string") return undefined;
  const t = tool.trim().toLowerCase();
  if (!t) return undefined;
  const ns = typeof namespace === "string" ? namespace.trim().toLowerCase() : "";
  if (!ns) return undefined;
  return EXT_TOOL_TITLES[`${ns}.${t}`];
}

// ---------------------------------------------------------------------------
// 协作 / 子任务动态（`collabAgentToolCall.tool` / `subAgentActivity.kind`）。
// Wire: `app-server-protocol/.../v2/item.rs`（serde camelCase）。
// ---------------------------------------------------------------------------

const COLLAB_TOOL_TITLES: Record<string, string> = {
  spawnagent: "委派子任务",
  sendinput: "子任务输入",
  resumeagent: "恢复子任务",
  wait: "等待子任务",
  closeagent: "关闭子任务",
  sendmessage: "消息发送",
  followuptask: "子任务跟进",
  interruptagent: "中断子任务",
  listagents: "会话管理",
};

export function getCollabCardTitle(tool: unknown): string | undefined {
  if (typeof tool !== "string") return undefined;
  const key = tool.trim().toLowerCase();
  if (!key) return undefined;
  return COLLAB_TOOL_TITLES[key];
}

const SUB_ACTIVITY_TITLES: Record<string, string> = {
  started: "子任务开始",
  interacted: "子任务交互",
  interrupted: "子任务中断",
  completed: "子任务完成",
};

export function getSubActivityTitle(kind: unknown): string | undefined {
  if (typeof kind !== "string") return undefined;
  const key = kind.trim().toLowerCase();
  if (!key) return undefined;
  return SUB_ACTIVITY_TITLES[key];
}

// ---------------------------------------------------------------------------
// 兜底：仍直接透出协议 type 的英文 ThreadItem（如 sleep/review），给中文别名。
// ---------------------------------------------------------------------------

const THREAD_TYPE_TITLES: Record<string, string> = {
  sleep: "等待",
  enteredreviewmode: "进入复核",
  exitedreviewmode: "退出复核",
  contextcompaction: "上下文压缩",
  plan: "任务规划",
  reasoning: "思考过程",
  imageview: "查看图片",
  imagegeneration: "生成图片",
  websearch: "网络搜索",
  commandexecution: "命令执行",
  filechange: "文件编辑",
  mcptoolcall: "MCP 调用",
  dynamictoolcall: "工具调用",
  collabagenttoolcall: "协作任务",
  subagentactivity: "子任务动态",
  functioncalloutput: "工具调用",
  agentmessage: "助手回复",
  usermessage: "用户消息",
};

/** 协议 type 兜底中文（大小写不敏感），未知返回 undefined。 */
export function getThreadTypeTitle(type: unknown): string | undefined {
  if (typeof type !== "string") return undefined;
  const key = type.trim().toLowerCase();
  if (!key) return undefined;
  return THREAD_TYPE_TITLES[key];
}

/** `FunctionCallOutput.output: string | ContentItem[]` 取纯文本（截断由调用方做）。 */
export function getFunctionCallText(output: unknown): string {
  if (typeof output === "string") return output;
  if (Array.isArray(output)) {
    const parts: string[] = [];
    for (const c of output) {
      const o = (c ?? {}) as Record<string, unknown>;
      if (typeof o.text === "string" && o.text.trim()) parts.push(o.text as string);
      if (parts.join("\n").length > 4000) break;
    }
    return parts.join("\n");
  }
  if (output == null) return "";
  try {
    return JSON.stringify(output);
  } catch {
    return String(output);
  }
}

/** 通用短文本（prompt/query/path 类字段），去空白。 */
export function asShortText(v: unknown): string {
  return asQueryText(v);
}
