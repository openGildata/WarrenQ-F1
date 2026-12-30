import { create } from "zustand";
import { DocumentChannel, type DocumentEvent, type Scope } from "./channel";
import { editable, type FileKind, fileName } from "./files";
import { fileVersion, watchFile } from "./fileWatcher";

type Tab = { id: string; path: string };
type State = {
  scope: Scope | null;
  files: string[];
  tabs: Tab[];
  active: Tab | null;
  kind: FileKind;
  frame: string;
  busy: boolean;
  ready: boolean;
  editing: boolean;
  dirty: boolean;
  saveUnconfirmed: boolean;
  text: string;
  savedText: string;
  error: string;
  notice: string;
};

const preview = {
  kind: "unknown" as const, ready: false, editing: false, dirty: false, saveUnconfirmed: false,
  text: "", savedText: "", error: "",
};
const initial: State = {
  ...preview, scope: null, files: [], tabs: [], active: null, frame: "", busy: false, notice: "",
};
export const useArtifacts = create<State>(() => initial);
const { getState: get, setState: set } = useArtifacts;
let channel: DocumentChannel | undefined;
let serial = 0;
type ExitReason = "close" | "switch";
let pendingExit: { scope: Scope; reason: ExitReason } | undefined;
let generation = 0;
// 仅记录已经打开过的页签，后台页签不占用监听，重新激活时补查版本。
const versions = new WeakMap<Tab, string | null | undefined>();
const saved = new WeakSet<Tab>();

function sameScope(scope: Scope) {
  return get().scope?.workspace === scope.workspace && get().scope?.thread === scope.thread;
}

function userName(): string | undefined {
  try {
    const profile = JSON.parse(sessionStorage.getItem("xiaoq.web.loginProfile") || "{}");
    return typeof profile.userName === "string" ? profile.userName : undefined;
  } catch {
    return undefined;
  }
}

function receive(event: DocumentEvent) {
  const state = get();
  if (event.type === "listening" && event.url && /^http:\/\/127\.0\.0\.1:\d+\/#[a-f0-9]{64}$/i.test(event.url)) {
    set({ frame: event.url });
  } else if (event.type === "disconnected") {
    channel = undefined;
    set({ error: event.message, ready: state.editing });
  } else if (event.id && event.id === state.active?.id && state.editing) {
    if (event.type === "dirty") set({ dirty: state.saveUnconfirmed || !!event.dirty });
    if (event.type === "save-request") void save();
  }
}

function connection() {
  const { scope } = get();
  if (!scope) throw new Error("请重新打开产物。");
  return channel ??= new DocumentChannel(scope, receive);
}

function dispose() {
  channel?.dispose();
  channel = undefined;
  set(initial);
}

// 切换时等待写盘回执。保存失败时保留编辑器和草稿，取消排队的退出操作。
async function run(action: () => Promise<void>) {
  if (get().busy) return;
  const current = generation;
  set({ busy: true, error: "", notice: "" });
  try {
    await action();
  } catch (error) {
    if (generation === current) {
      set({ error: error instanceof Error ? error.message : "文档操作失败，请重试。" });
      if (get().editing) pendingExit = undefined;
    }
  } finally {
    if (generation === current) {
      const pending = pendingExit;
      pendingExit = undefined;
      set({ busy: false });
      if (pending && get().scope === pending.scope) void exitPanel(pending.reason);
    }
  }
}

export function watchActive(tab: Tab) {
  if (!versions.has(tab)) return;
  return watchFile(tab.path, (version, notified) => {
    const state = get();
    if (state.active !== tab) return true;
    if (state.busy) return false;
    const previous = versions.get(tab);
    // 外部工具覆盖后可能保留原时间戳。收到明确的文件事件仍要重读，排除本次保存的回声。
    const ownWrite = notified && saved.delete(tab);
    if (version === previous && (!notified || ownWrite || version === null)) return true;
    if (version === null) {
      versions.set(tab, null);
      set({ notice: "文件已被移走或删除，恢复后将重新读取。" });
    } else if (state.editing || state.dirty || state.saveUnconfirmed) {
      // 即使尚无 dirty 通知，单元格也可能正在输入，绝不自动提交或丢弃草稿。
      const notice = "文件已在外部修改。当前编辑已保留，取消编辑可读取最新内容。";
      if (state.notice !== notice) set({ notice });
    } else {
      void run(() => load(tab.path, true, version));
    }
    return true;
  });
}

async function load(path: string, reload = false, version?: string | null) {
  const { tabs } = get();
  const existing = tabs.find((t) => t.path === path);
  const current = generation;
  const automatic = version !== undefined;
  // 在读取内容前取基线，首次打开期间发生的覆盖由订阅后的复查捕获。
  if (!automatic) version = await fileVersion(path);
  if (current !== generation) return;
  const known = existing && versions.has(existing);
  // Office 可能保留相同文档编号的内存内容，版本变化后用新编号重新打开。
  if (known && (version === undefined || version !== versions.get(existing))) reload = true;
  if (reload && existing) channel?.closeDocument(existing.id);
  const tab = existing && !reload ? existing : { path, id: "doc" + ++serial };
  if (known) versions.set(tab, version);
  set({
    ...preview,
    active: tab,
    tabs: existing ? tabs.map((t) => t === existing ? tab : t) : [...tabs, tab],
  });
  if (known && version === null) throw new Error("文件已被移走或删除，恢复后将重新读取。");
  try {
    const opened = await connection().send("open", tab.id, { path, user: userName() });
    if (get().active !== tab) return;
    versions.set(tab, version);
    const text = opened.text ?? "";
    set({ ready: true, kind: opened.kind ?? "unknown", text, savedText: text });
  } catch (error) {
    // 覆盖期间可能短暂占用文件。只重试一次，后续仍可由下一次写入唤醒。
    if (!automatic || !channel || get().active !== tab) throw error;
    await new Promise(resolve => window.setTimeout(resolve, 650));
    if (get().active === tab && channel) await load(path, true);
  }
}

async function finishEdit(explicit = false) {
  const { active, editing, text, dirty } = get();
  if (!active || !editing) return;
  if (!channel) throw new Error("暂时无法保存，请先复制需要保留的修改，再重新打开文档。");
  let wrote = false;
  if (get().kind === "office") {
    // Excel 在单元格仍处于输入状态时可能还没有发出修改事件。
    await channel.send("commit", active.id);
    if (explicit || get().dirty) {
      // Office 导出快照时可能先清除修改标记。写盘失败后仍需重试，直到保存成功或主动取消。
      set({ saveUnconfirmed: true, dirty: true });
      const { copyPath } = await channel.send("save", active.id);
      wrote = true;
      set({ saveUnconfirmed: false, dirty: false });
      if (copyPath) {
        set({ notice: "已另存为 " + fileName(copyPath) + "，原文件未覆盖。" });
        channel.closeDocument(active.id);
        set({ editing: false, dirty: false, tabs: get().tabs.filter((tab) => tab !== active) });
        await load(copyPath);
        return;
      }
    }
    await channel.send("readonly", active.id, { readOnly: true });
  } else if (dirty) {
    await channel.send("save", active.id, { text });
    wrote = true;
  }
  // 只在写盘成功后接受新版本，避免自己的保存通知触发重新打开。
  if (wrote) {
    versions.set(active, await fileVersion(active.path));
    saved.add(active);
  }
  set({ editing: false, dirty: false, savedText: text });
}

export function syncFiles(scope: Scope, files: string[]) {
  if (sameScope(scope)) set({ files });
}

export function show(scope: Scope, files: string[], path: string) {
  if (!files.includes(path)) return;
  if (sameScope(scope)) return activate(path);
  return run(async () => {
    if (get().scope) {
      await finishEdit();
      dispose();
    }
    set({ scope, files, busy: true });
    await load(path);
  });
}

export function activate(path: string) {
  if (get().active?.path === path && get().ready) return;
  return run(async () => {
    await finishEdit();
    await load(path, path === get().active?.path);
  });
}

export function edit() {
  return run(async () => {
    const { active, ready, kind } = get();
    if (!active || !ready || !editable(kind)) return;
    if (kind === "office") {
      await connection().send("readonly", active.id, { readOnly: false });
    }
    set({ editing: true });
  });
}

export function changeText(text: string) {
  if (get().editing && !get().busy) set({ text, dirty: text !== get().savedText });
}

export function save() {
  return run(() => finishEdit(true));
}

export function cancel() {
  return run(async () => {
    const { active } = get();
    // 放弃草稿后重读磁盘，也能看到编辑期间其他程序保存的最新内容。
    if (active) await load(active.path, true);
  });
}

export function closeTab(path?: string) {
  return run(async () => {
    const { tabs, active, frame } = get();
    const kept = path ? tabs.filter((tab) => tab.path !== path) : [];
    for (const tab of tabs) if (!path || tab.path === path) channel?.closeDocument(tab.id);
    if (path && active?.path !== path) {
      set({ tabs: kept });
      return;
    }
    // 关闭时直接丢弃草稿，自动选中相邻页签也不提交正在输入的单元格。
    const index = active ? tabs.indexOf(active) : -1;
    const next = kept[Math.min(index, kept.length - 1)] ?? null;
    if (!next) {
      channel?.dispose();
      channel = undefined;
    }
    set({ ...preview, tabs: kept, active: next, frame: next ? frame : "" });
    if (next) await load(next.path);
  });
}

export function reveal(path: string) {
  return run(async () => { await connection().send("reveal", "folder", { path }); });
}

function exitPanel(reason: ExitReason) {
  const { scope, busy, editing, ready } = get();
  if (!scope) return;
  if (busy && !editing && !ready) {
    // 打开大文档时允许直接退出；旧连接的异步结果不能污染下一段对话。
    generation++;
    pendingExit = undefined;
    dispose();
    return;
  }
  if (busy) {
    // 用户主动关闭后，即使随后发生会话清理，也不能再触发自动保存。
    if (pendingExit?.scope !== scope || reason === "close") pendingExit = { scope, reason };
    return;
  }
  if (reason === "close") return dispose();
  return run(async () => {
    await finishEdit();
    dispose();
  });
}

export function hide() {
  return exitPanel("close");
}

export function leave(scope: Scope) {
  if (sameScope(scope)) return exitPanel("switch");
}
