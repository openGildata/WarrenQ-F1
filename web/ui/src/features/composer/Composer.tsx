// 共用聊天输入框（Home 新建任务页 + Chat 对话页）。
// 输入底层使用 Quill（theme snow + toolbar:false 纯输入）。
// 外层视觉：白底 + 135deg AI 渐变描边 + 8px 圆角 + 12px 内边距；
// 上为 Quill 编辑区，下为工具条（左：模型/技能/专家胶囊，右：附件/圆形发送）。
// 工具条全部使用 shared/ui-kit 组件 + 真实数据（非占位按钮）：
// - 模型：DropdownSelect 接 model/list；Home 写 store.preferredModel，Chat 走 onModelChange；
// - 技能/专家：DropdownSelect 接 skills/list、expert/list，选中插入 skill-chip/expert-chip blot；
// - `@`/`/`：光标前 word 以 `@`/`/` 开头时弹文件/技能列表，选中插入 file-card/skill-chip；
// - 附件：三路统一插 file-card 真实绝对路径（不做上传，只有元数据参与发送）——
//   ① 菜单「添加文件/文件夹」走 `plugin:dialog|open` 手动选；
//   ② 粘贴文件由壳侧 `read_clipboard_files` 读 CF_HDROP（WebView2 的 File 无 path）；
//   ③ 拖放由壳侧 `tauri://drag-drop` 事件给路径 + `read_paths_info` 补目录标记。
//   ②③ 不再弹任何选择框；浏览器端拿不到真实路径，只提示不支持；
// - 发送：Tooltip 深色“发送”，空文本/disabled 时禁用；生成中切暂停键点停（running+onInterrupt）。
// 键盘：弹窗打开时 ↑↓/←→/Enter/Esc 由弹窗消费；否则无修饰键 Enter 发送，
// Shift/Ctrl/Alt/Meta+Enter 换行；IME 合成中 Enter 不发送。
// 对外 imperative 句柄供推荐问题填入/聚焦/清空（对齐源 insertRichText 语义：替换+聚焦）。
// getText() 按源格式序列化 embed：`[skill .../]`、`[file .../]`、`[expert .../]`。
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import Quill from "quill";
import "quill/dist/quill.snow.css";
import "./composer.css";
import { DropdownSelect } from "../../shared/ui-kit/DropdownSelect";
import type { DropdownSelectItem } from "../../shared/ui-kit/DropdownSelect";
import { showConfirmModal } from "../../shared/ui-kit";
import { Tooltip } from "../../shared/ui-kit/Tooltip";
import { FolderIcon } from "../../shared/ui-kit/icons";
import { fetchModels } from "../../api/xiaoq";
import type { ModelItem } from "../../api/types";
import { fetchExpertList } from "../../entities/expert/api";
import { ensureExpertReady } from "../../entities/expert/ensureExpertReady";
import { fetchWorkspaceFiles } from "../../entities/workspace/api";
import { currentWorkspace, useWebStore } from "../../app/store";
import { navigate } from "../../app/routing";
import { FilePopup, type FilePopupHandle } from "./FilePopup";
import { SkillPopup, type SkillPopupHandle } from "./SkillPopup";
import { useComposerSkills } from "./useComposerSkills";
import {
  registerComposerBlots,
  serializeExpertTag,
  serializeFileTag,
  serializeSkillTag,
  type ExpertBlotValue,
  type FileBlotValue,
  type SkillBlotValue,
} from "./quillBlots";
import type { FileOption, PopupPosition, SkillOption } from "./types";
import {
  parseComposerSegments,
  type ComposerSegment,
} from "../../shared/lib/composerTags";
import {
  desktopInvoke,
  isDesktopShell,
  onTauriDragDrop,
  readClipboardFiles,
  readPathsInfo,
  saveClipboardImage,
  type DesktopPathInfo,
} from "../../shared/lib/tauriBridge";

export const COMPOSER_PLACEHOLDER =
  "可以拖拽添加图片、文档等附件，@快速引用文件，“/”快速引用技能";

export interface ComposerHandle {
  focus: () => void;
  /** 替换全文并聚焦（推荐问题点击用，对齐源 insertRichText：clear + insert + focus）。 */
  insertText: (text: string) => void;
  /** 在光标处插入（技能/专家/附件用，不覆盖已有草稿）。 */
  appendText: (text: string) => void;
  /** 插入专家小卡片（对源 insertExpert：召唤后跳 home 自动带入）。 */
  insertExpert: (expert: {
    expertId: string;
    slug: string;
    name: string;
    pictureUrl: string;
    installPath?: string;
    agentsMdPath?: string;
  }) => void;
  /** 插入技能小卡片（对源 insertSkill：立即使用只挂 chip，text 留空）。 */
  insertSkill: (skill: {
    skillKey: string;
    name: string;
    description?: string;
    originType?: "user-created" | "gildata-official" | "community-shared";
    path?: string;
    dir?: string;
  }) => void;
  /** 填文本并把光标落到 cursorAfter 之后（对源 cursorAfter：定时骨架落任务目标后）。 */
  insertTextWithCursor: (text: string, cursorAfter?: string) => void;
  clear: () => void;
  getText: () => string;
}

const MODEL_ICON_BG = "linear-gradient(-45deg, #0080ff 0%, #c955ff 100%)";

const POPUP_WIDTH = 480;
const POPUP_HEIGHT = 380;
const POPUP_GAP = 6;
const VIEWPORT_MARGIN = 8;

/** Quill 内容 → 纯文本 + 结构化标签（与源 `quill-editor.getText()` 一致）。 */
function readComposerText(quill: Quill): string {
  const delta = quill.getContents();
  let text = "";
  for (const op of delta.ops) {
    if (typeof op.insert === "string") {
      text += op.insert;
      continue;
    }
    if (op.insert === null || typeof op.insert !== "object") continue;
    const embed = op.insert as Record<string, unknown>;
    if ("skill-chip" in embed) {
      text += serializeSkillTag(embed["skill-chip"] as SkillBlotValue);
    } else if ("file-card" in embed) {
      text += serializeFileTag(embed["file-card"] as FileBlotValue);
    } else if ("expert-chip" in embed) {
      text += serializeExpertTag(embed["expert-chip"] as ExpertBlotValue);
    }
  }
  return text.replace(/\u00A0/g, " ").replace(/\n$/, "");
}

/** 是否含可发送内容（正文或 chip/card embed）。 */
function hasComposerContent(quill: Quill): boolean {
  const delta = quill.getContents();
  for (const op of delta.ops) {
    if (typeof op.insert === "string") {
      if (op.insert.replace(/\u00A0/g, " ").replace(/\n/g, "").trim()) {
        return true;
      }
      continue;
    }
    if (op.insert && typeof op.insert === "object") return true;
  }
  return false;
}

/** 以光标为锚点计算 fixed 弹窗位置（视口钳制，空间不足时翻面）。 */
function computePopupPosition(quill: Quill, triggerIndex: number): PopupPosition {
  const editorRect = quill.root.getBoundingClientRect();
  const bounds = quill.getBounds(triggerIndex);
  const caretTop = editorRect.top + (bounds?.top ?? 0);
  const caretHeight = bounds?.height ?? 22;
  const caretBottom = caretTop + caretHeight;

  // 弹窗优先放在整个输入卡外侧，避免盖住工具条（源按光标定位，Home 中部
  // 输入卡会正好压到工具条）。容器缺失时回退到光标位置。
  const container = quill.root.closest(".agent-chat__input");
  const containerRect = container?.getBoundingClientRect();
  const aboveAnchor = containerRect?.top ?? caretTop;
  const belowAnchor = containerRect?.bottom ?? caretBottom;
  const spaceAbove = aboveAnchor - VIEWPORT_MARGIN;
  const spaceBelow = window.innerHeight - belowAnchor - VIEWPORT_MARGIN;
  const fitsAbove = spaceAbove >= POPUP_HEIGHT + POPUP_GAP;
  const fitsBelow = spaceBelow >= POPUP_HEIGHT + POPUP_GAP;
  const below = !fitsAbove && fitsBelow
    ? true
    : !fitsBelow && fitsAbove
      ? false
      : !fitsAbove && !fitsBelow
        ? spaceBelow >= spaceAbove
        : false;

  const idealTop = below
    ? belowAnchor + POPUP_GAP
    : aboveAnchor - POPUP_HEIGHT - POPUP_GAP;
  const maxTop = Math.max(VIEWPORT_MARGIN, window.innerHeight - POPUP_HEIGHT - VIEWPORT_MARGIN);
  const top = Math.min(Math.max(idealTop, VIEWPORT_MARGIN), maxTop);

  const editorLeft = editorRect.left;
  const desiredLeft = editorLeft + (bounds?.left ?? 0);
  const maxLeft = window.innerWidth - POPUP_WIDTH - VIEWPORT_MARGIN;
  const left = maxLeft < VIEWPORT_MARGIN
    ? VIEWPORT_MARGIN
    : Math.min(Math.max(VIEWPORT_MARGIN, desiredLeft), maxLeft);

  return { top, left, below };
}

function SkillIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        d="M7.20005 9.85828L4.99627 13.7805C4.56163 14.554 3.54803 14.7727 2.83311 14.2472C2.15922 13.7519 2.03047 12.7964 2.5492 12.1404L7.2 6.25828"
        stroke="#1E1F1F"
        strokeWidth="1.2"
        strokeLinecap="round"
      />
      <path
        d="M5.12095 2.05812C5.59434 1.41411 6.46819 1.22257 7.13835 1.65816C8.05433 2.25352 9.37589 3.19396 10.6564 4.39609C12.4936 6.12081 13.8419 8.08689 14.3027 8.796C14.4097 8.96071 14.3998 9.17205 14.2834 9.33033C14.1389 9.52702 13.8721 9.58651 13.6586 9.46819C12.768 8.97466 10.4688 7.70062 8.87609 6.81807C7.88829 6.27071 6.52154 5.71856 5.38563 5.29813C4.35792 4.91775 3.94999 3.65113 4.59903 2.76816L5.12095 2.05812Z"
        stroke="#1E1F1F"
        strokeWidth="1.2"
      />
      <path
        d="M13.1413 11.7689L12.0187 11.3947L11.6444 10.272C11.5227 9.90933 10.9227 9.90933 10.8009 10.272L10.4267 11.3947L9.304 11.7689C9.12267 11.8293 9 11.9991 9 12.1902C9 12.3813 9.12267 12.5511 9.304 12.6116L10.4267 12.9858L10.8009 14.1084C10.8613 14.2898 11.032 14.4124 11.2231 14.4124C11.4142 14.4124 11.584 14.2898 11.6453 14.1084L12.0196 12.9858L13.1422 12.6116C13.3236 12.5511 13.4462 12.3813 13.4462 12.1902C13.4462 11.9991 13.3236 11.8293 13.1422 11.7689H13.1413Z"
        fill="#1C1F21"
      />
      <path
        d="M4.104 6.32578L3.26311 6.04578L2.98222 5.204C2.89156 4.932 2.44089 4.932 2.35022 5.204L2.06933 6.04578L1.22844 6.32578C1.09244 6.37111 1 6.49822 1 6.64222C1 6.78622 1.09244 6.91333 1.22844 6.95867L2.06933 7.23867L2.35022 8.08044C2.39556 8.21644 2.52267 8.308 2.66578 8.308C2.80889 8.308 2.93689 8.21556 2.98133 8.08044L3.26222 7.23867L4.10311 6.95867C4.23911 6.91333 4.33156 6.78622 4.33156 6.64222C4.33156 6.49822 4.24 6.37111 4.104 6.32578Z"
        fill="#1C1F21"
      />
    </svg>
  );
}

function ExpertIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        d="M8.00011 6.44455C9.35014 6.44455 10.4446 5.35014 10.4446 4.00011C10.4446 2.65008 9.35014 1.55566 8.00011 1.55566C6.65008 1.55566 5.55566 2.65008 5.55566 4.00011C5.55566 5.35014 6.65008 6.44455 8.00011 6.44455Z"
        stroke="#1C1F21"
        strokeWidth="1.33333"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M12.233 13.7923C11.1441 14.1354 9.70318 14.4448 8.00007 14.4448C6.29696 14.4448 4.85607 14.1354 3.76718 13.7923C3.00274 13.5514 2.60096 12.7079 2.9254 11.9745C3.78762 10.027 5.7334 8.66699 8.00007 8.66699"
        stroke="#1C1F21"
        strokeWidth="1.33333"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M14.1413 8.98862L13.0187 8.61439L12.6444 7.49173C12.5227 7.12906 11.9227 7.12906 11.8009 7.49173L11.4267 8.61439L10.304 8.98862C10.1227 9.04906 10 9.21884 10 9.40995C10 9.60106 10.1227 9.77084 10.304 9.83128L11.4267 10.2055L11.8009 11.3282C11.8613 11.5095 12.032 11.6322 12.2231 11.6322C12.4142 11.6322 12.584 11.5095 12.6453 11.3282L13.0196 10.2055L14.1422 9.83128C14.3236 9.77084 14.4462 9.60106 14.4462 9.40995C14.4462 9.21884 14.3236 9.04906 14.1422 8.98862H14.1413Z"
        fill="#1C1F21"
      />
      <path
        d="M4.104 6.32578L3.26311 6.04578L2.98222 5.204C2.89156 4.932 2.44089 4.932 2.35022 5.204L2.06933 6.04578L1.22844 6.32578C1.09244 6.37111 1 6.49822 1 6.64222C1 6.78622 1.09244 6.91333 1.22844 6.95867L2.06933 7.23867L2.35022 8.08044C2.39556 8.21644 2.52267 8.308 2.66578 8.308C2.80889 8.308 2.93689 8.21556 2.98133 8.08044L3.26222 7.23867L4.10311 6.95867C4.23911 6.91333 4.33156 6.78622 4.33156 6.64222C4.33156 6.49822 4.24 6.37111 4.104 6.32578Z"
        fill="#1C1F21"
      />
    </svg>
  );
}

function AttachIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        d="M6.88932 4.44358V10.4436C6.88932 11.1796 7.48666 11.7769 8.22266 11.7769C8.95866 11.7769 9.55599 11.1796 9.55599 10.4436V4.22135C9.55599 2.74847 8.36221 1.55469 6.88932 1.55469C5.41643 1.55469 4.22266 2.74847 4.22266 4.22135V10.4436C4.22266 12.6525 6.01377 14.4436 8.22266 14.4436C10.4315 14.4436 12.2227 12.6525 12.2227 10.4436V4.44358"
        stroke="#1C1F21"
        strokeWidth="1.33333"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function ArrowUpIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="white"
      strokeWidth="1.33"
      strokeLinecap="round"
      strokeLinejoin="round"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path d="M8 2.5V13.5" />
      <path d="M4 6.5L8 2.5L12 6.5" />
    </svg>
  );
}

function StopIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      fill="currentColor"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <rect x="3.5" y="3.5" width="9" height="9" rx="1.5" />
    </svg>
  );
}

interface ComposerProps {
  onSend: (text: string) => void;
  /** 发送中：禁用编辑区（兼容旧调用；与 running 同为忙态）。 */
  sending?: boolean;
  disabled?: boolean;
  /** 生成中：发送键切暂停键，点击走 onInterrupt。 */
  running?: boolean;
  onInterrupt?: () => void;
  /** 发送后是否立即清空输入框（Chat 默认清空；Home 等 thread 建好后再清）。 */
  clearOnSend?: boolean;
  /** 受控模型值；不传则读写 store.preferredModel。 */
  model?: string | null;
  /** 模型切换回调；不传则只更新 store.preferredModel（Home）。 */
  onModelChange?: (model: string) => void;
  placeholder?: string;
}

export const Composer = forwardRef<ComposerHandle, ComposerProps>(
  function Composer(
    {
      onSend,
      sending = false,
      disabled = false,
      running = false,
      onInterrupt,
      clearOnSend = true,
      model,
      onModelChange,
      placeholder = COMPOSER_PLACEHOLDER,
    },
    ref,
  ) {
    const mountRef = useRef<HTMLDivElement | null>(null);
    const quillRef = useRef<Quill | null>(null);
    const onSendRef = useRef(onSend);
    const [hasText, setHasText] = useState(false);
    const [models, setModels] = useState<ModelItem[]>([]);
    const [expertItems, setExpertItems] = useState<DropdownSelectItem[]>([]);
    const [expertOptions, setExpertOptions] = useState<SkillOption[]>([]);
    const [fileOptions, setFileOptions] = useState<FileOption[]>([]);
    const [filesLoading, setFilesLoading] = useState(false);
    const [skillPopup, setSkillPopup] = useState<{
      triggerIndex: number;
      query: string;
      position: PopupPosition;
    } | null>(null);
    const [filePopup, setFilePopup] = useState<{
      triggerIndex: number;
      query: string;
      position: PopupPosition;
    } | null>(null);
    const skillPopupRef = useRef<SkillPopupHandle | null>(null);
    const filePopupRef = useRef<FilePopupHandle | null>(null);
    const filesLoadingRef = useRef(false);
    const lastCursorRef = useRef<number | null>(null);
    // chip 插入的 rAF 定位序号：后一次编辑使前一次 rAF 作废，避免“先挂 chip 再追文本”时旧定位把光标拉回 chip 后（文字中间）。
    const embedSeqRef = useRef(0);
    const { preferredModel, setPreferredModel, workspaces, currentWorkspaceId } = useWebStore();
    const ws = currentWorkspace(workspaces, currentWorkspaceId);
    const { skillItems, skillOptions, refreshSkills } = useComposerSkills(ws?.cwd);

    // 粘贴还原用：paste 监听闭包内读最新目录，避免 effect 重挂。
    const skillOptionsRef = useRef<SkillOption[]>([]);
    skillOptionsRef.current = skillOptions;
    const expertOptionsRef = useRef<SkillOption[]>([]);
    expertOptionsRef.current = expertOptions;
    const fileOptionsRef = useRef<FileOption[]>([]);
    fileOptionsRef.current = fileOptions;
    // 截图落盘目录：粘贴监听在 mount effect 里（只跑一次），工作区可能后选 → 走 ref。
    const workspaceCwdRef = useRef<string>("");
    workspaceCwdRef.current = ws?.cwd ?? "";
    // 粘贴/拖放订阅在 mount effect 里（只跑一次），插入逻辑随渲染更新 → 走 ref 引用。
    const insertFileInfosRef = useRef<(infos: DesktopPathInfo[]) => void>(() => {});
    const closePopupsRef = useRef<() => void>(() => {});
    onSendRef.current = onSend;

    const onInterruptRef = useRef(onInterrupt);
    onInterruptRef.current = onInterrupt;
    const runningRef = useRef(running);
    runningRef.current = running;
    const sendingRef = useRef(sending);
    sendingRef.current = sending;

    const submitRef = useRef(() => {});
    submitRef.current = () => {
      // 生成中点发送键 = 中断（暂停键行为）。
      if (runningRef.current || sendingRef.current) {
        onInterruptRef.current?.();
        return;
      }
      const q = quillRef.current;
      if (!q || disabled) return;
      const text = readComposerText(q).trim();
      if (!text) return;
      onSendRef.current(text);
      if (clearOnSend) {
        q.setText("");
        setHasText(false);
        q.focus();
      }
    };

    const appendRef = useRef((text: string) => {});
    appendRef.current = (text: string) => {
      const q = quillRef.current;
      if (!q || !text) return;
      // 后一次编辑：作废之前 chip 的 rAF 定位，本次同步把光标放到文字后。
      embedSeqRef.current += 1;
      try {
        const sel = q.getSelection();
        const idx = Math.max(0, sel ? sel.index : q.getLength() - 1);
        q.insertText(idx, text, "api");
        q.setSelection(idx + text.length, 0);
      } catch {
        q.setText(`${q.getText().replace(/\s+$/, "")} ${text}`);
      }
      q.focus();
    };

    useImperativeHandle(
      ref,
      () => ({
        focus() {
          quillRef.current?.focus();
        },
        insertText(text: string) {
          const q = quillRef.current;
          if (!q) return;
          q.setText(text);
          // setText 尾部带换行，光标置于末尾文本处。
          try {
            q.setSelection(Math.max(0, q.getLength() - 1), 0);
          } catch {
            // ignore
          }
          q.focus();
        },
        appendText(text: string) {
          appendRef.current(text);
        },
        insertExpert(expert: {
          expertId: string;
          slug: string;
          name: string;
          pictureUrl: string;
          installPath?: string;
          agentsMdPath?: string;
        }) {
          insertEmbedAt("expert-chip", {
            expertId: expert.expertId,
            slug: expert.slug ?? "",
            name: expert.name,
            pictureUrl: expert.pictureUrl ?? "",
            ...(expert.installPath ? { installPath: expert.installPath } : {}),
            ...(expert.agentsMdPath ? { agentsMdPath: expert.agentsMdPath } : {}),
          });
        },
        insertSkill(skill: {
          skillKey: string;
          name: string;
          description?: string;
          originType?: "user-created" | "gildata-official" | "community-shared";
          path?: string;
          dir?: string;
        }) {
          insertEmbedAt("skill-chip", {
            skillKey: skill.skillKey,
            name: skill.name,
            ...(skill.description ? { description: skill.description } : {}),
            ...(skill.originType ? { originType: skill.originType } : {}),
            ...(skill.path ? { path: skill.path } : {}),
            ...(skill.dir ? { dir: skill.dir } : {}),
          });
        },
        insertTextWithCursor(text: string, cursorAfter?: string) {
          const q = quillRef.current;
          if (!q) return;
          q.setText(text);
          try {
            const needle = (cursorAfter ?? "").trim();
            if (needle) {
              const idx = text.indexOf(needle);
              if (idx >= 0) {
                q.setSelection(idx + needle.length, 0);
                q.focus();
                return;
              }
            }
            q.setSelection(Math.max(0, q.getLength() - 1), 0);
          } catch {
            // ignore
          }
          q.focus();
        },
        clear() {
          const q = quillRef.current;
          if (!q) return;
          q.setText("");
          setHasText(false);
          q.focus();
        },
        getText() {
          const q = quillRef.current;
          return q ? readComposerText(q) : "";
        },
      }),
      [],
    );

    const openPopupRef = useRef<{
      skill: typeof skillPopup;
      file: typeof filePopup;
    }>({ skill: null, file: null });
    openPopupRef.current = { skill: skillPopup, file: filePopup };

    function closePopups() {
      setSkillPopup(null);
      setFilePopup(null);
    }
    closePopupsRef.current = closePopups;

    async function loadWorkspaceFiles() {
      if (!ws || filesLoadingRef.current) return;
      const cwd = ws.cwd;
      const workspaceId = currentWorkspaceId;
      filesLoadingRef.current = true;
      setFilesLoading(true);
      try {
        const list = await fetchWorkspaceFiles(cwd);
        if (useWebStore.getState().currentWorkspaceId === workspaceId) {
          setFileOptions(list);
        }
      } catch {
        // 失败保持旧列表/空态。
      } finally {
        filesLoadingRef.current = false;
        setFilesLoading(false);
      }
    }

    /** 在替换区插入 embed + 尾随 NBSP，并把光标移到 chip 后。 */
    function insertEmbedAt(
      kind: "skill-chip" | "file-card" | "expert-chip",
      value: unknown,
      replace?: { index: number; length: number },
    ) {
      const q = quillRef.current;
      if (!q) return;
      const seq = (embedSeqRef.current += 1);
      const end = Math.max(0, q.getLength() - 1);
      let index = end;
      if (replace) {
        index = Math.min(replace.index, end);
        q.deleteText(index, Math.min(replace.length, Math.max(0, end - index)), "api");
      } else {
        const selection = q.getSelection();
        index = Math.min(selection?.index ?? lastCursorRef.current ?? end, end);
      }
      q.insertEmbed(index, kind, value, "api");
      q.insertText(index + 1, "\u00A0", "api");
      setHasText(hasComposerContent(q));
      requestAnimationFrame(() => {
        // 已被后一次编辑（追文本）作废则不回拉光标，否则光标会落在 chip 与文字中间。
        if (embedSeqRef.current !== seq) return;
        q.focus();
        q.setSelection(index + 2, 0, "api");
      });
    }

    function insertSkillOption(
      item: SkillOption,
      replace?: { index: number; length: number },
    ) {
      insertEmbedAt(
        "skill-chip",
        {
          skillKey: item.skillKey,
          name: item.name,
          ...(item.description ? { description: item.description } : {}),
          ...(item.originType ? { originType: item.originType } : {}),
          ...(item.missing ? { missing: true } : {}),
          ...(item.path ? { path: item.path } : {}),
        },
        replace,
      );
    }

    function insertExpertOption(
      item: SkillOption,
      replace?: { index: number; length: number },
    ) {
      insertEmbedAt(
        "expert-chip",
        {
          expertId: item.skillKey,
          slug: item.slug ?? "",
          name: item.name,
          pictureUrl: item.pictureUrl ?? "",
          ...(item.installPath ? { installPath: item.installPath } : {}),
          ...(item.agentsMdPath ? { agentsMdPath: item.agentsMdPath } : {}),
        },
        replace,
      );
      // 输入框选中（`/` 弹窗 + 专家下拉共用）：插入即返回，后台静默补齐依赖技能，不阻塞输入。
      const slug = (item.slug ?? "").trim() || item.skillKey.trim();
      const cwd = ws?.cwd?.trim() ?? "";
      if (!slug || !cwd) return;
      void ensureExpertReady({ slug, cwd }).catch((e) => {
        console.warn("[composer] ensureExpertReady failed", e);
      });
    }

    function insertFileOption(
      item: FileOption,
      replace?: { index: number; length: number },
    ) {
      insertEmbedAt(
        "file-card",
        {
          path: item.path,
          name: item.name,
          isDirectory: item.isDirectory === true,
        },
        replace,
      );
    }

    /** 批量插入真实路径文件卡（粘贴/拖放/系统选择三路共用；一次会话只重排一次光标）。 */
    function insertFileInfos(infos: DesktopPathInfo[]) {
      const q = quillRef.current;
      if (!q || infos.length === 0) return;
      const seq = (embedSeqRef.current += 1);
      const end = Math.max(0, q.getLength() - 1);
      const sel = q.getSelection();
      let idx = Math.min(sel ? sel.index : lastCursorRef.current ?? end, end);
      const len = sel ? sel.length : 0;
      if (len > 0) {
        q.deleteText(idx, Math.min(len, Math.max(0, end - idx)), "api");
      }
      for (const info of infos) {
        const path = info.path?.trim();
        if (!path) continue;
        q.insertEmbed(
          idx,
          "file-card",
          {
            path,
            name: info.name?.trim() || path,
            isDirectory: info.isDirectory === true,
          },
          "api",
        );
        idx += 1;
        q.insertText(idx, " ", "api");
        idx += 1;
      }
      setHasText(hasComposerContent(q));
      requestAnimationFrame(() => {
        if (embedSeqRef.current !== seq) return;
        q.focus();
        q.setSelection(idx, 0, "api");
      });
    }
    insertFileInfosRef.current = insertFileInfos;

    function handleSkillPopupSelect(item: SkillOption) {
      const popup = skillPopup;
      closePopups();
      if (!popup) return;
      const replace = {
        index: popup.triggerIndex,
        length: 1 + popup.query.length,
      };
      if (item.type === "expert") {
        insertExpertOption(item, replace);
      } else {
        insertSkillOption(item, replace);
      }
    }

    function handleFilePopupSelect(item: FileOption) {
      const popup = filePopup;
      closePopups();
      if (!popup) return;
      insertFileOption(item, {
        index: popup.triggerIndex,
        length: 1 + popup.query.length,
      });
    }

    const detectTriggerRef = useRef<() => void>(() => {});
    detectTriggerRef.current = () => {
      const q = quillRef.current;
      if (!q || disabled || sending || running) {
        closePopups();
        return;
      }
      const selection = q.getSelection();
      if (!selection) {
        closePopups();
        return;
      }
      const textBeforeCursor = q.getText(0, selection.index);
      const segmentMatch = /(\S+)$/.exec(textBeforeCursor);
      if (!segmentMatch) {
        closePopups();
        return;
      }
      const segment = segmentMatch[1];
      const firstChar = segment[0];
      if (firstChar !== "/" && firstChar !== "@") {
        closePopups();
        return;
      }
      const triggerIndex = selection.index - segment.length;
      const query = segment.slice(1);
      const position = computePopupPosition(q, triggerIndex);
      if (firstChar === "/") {
        setFilePopup(null);
        setSkillPopup({ triggerIndex, query, position });
        return;
      }
      setSkillPopup(null);
      if (!filePopup) {
        void loadWorkspaceFiles();
      }
      setFilePopup({ triggerIndex, query, position });
    };

    const handlePopupKeyRef = useRef<(event: KeyboardEvent) => boolean>(
      () => false,
    );
    handlePopupKeyRef.current = (event: KeyboardEvent) => {
      const active = skillPopup ?? filePopup;
      if (!active) return false;
      if (event.isComposing || event.keyCode === 229) return false;

      const isPlainEnter =
        event.key === "Enter" &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        !event.shiftKey;
      const isShortcutEnter =
        event.key === "Enter" &&
        !event.altKey &&
        !event.shiftKey &&
        (event.ctrlKey || event.metaKey);
      const popupHandle = skillPopup
        ? skillPopupRef.current
        : filePopupRef.current;

      switch (event.key) {
        case "ArrowUp":
          event.preventDefault();
          event.stopPropagation();
          popupHandle?.move(-1);
          return true;
        case "ArrowDown":
          event.preventDefault();
          event.stopPropagation();
          popupHandle?.move(1);
          return true;
        case "ArrowLeft":
          event.preventDefault();
          event.stopPropagation();
          popupHandle?.switchTab(-1);
          return true;
        case "ArrowRight":
          event.preventDefault();
          event.stopPropagation();
          popupHandle?.switchTab(1);
          return true;
        case "Enter":
          if (isPlainEnter || isShortcutEnter) {
            event.preventDefault();
            event.stopPropagation();
            popupHandle?.selectCurrent();
            return true;
          }
          return false;
        case "Escape":
          event.preventDefault();
          event.stopPropagation();
          closePopups();
          return true;
        default:
          return false;
      }
    };

    useEffect(() => {
      const el = mountRef.current;
      if (!el || quillRef.current) return;
      registerComposerBlots();
      const q = new Quill(el, {
        theme: "snow",
        placeholder,
        modules: {
          // 无工具栏：纯输入框，粘贴的富文本仍可保留基础格式，发送时取纯文本。
          toolbar: false,
        },
      });
      quillRef.current = q;
      const update = () => setHasText(hasComposerContent(q));
      q.on("text-change", update);

      // 用户输入后检测 `/`、`@` 触发器（api/silent 插入不触发）。
      q.on("text-change", (_delta, _old, source) => {
        if (source !== "user") return;
        const range = q.getSelection();
        if (range) lastCursorRef.current = range.index;
        window.setTimeout(() => detectTriggerRef.current(), 0);
      });

      q.on("selection-change", (range) => {
        if (!range) {
          closePopups();
          return;
        }
        lastCursorRef.current = range.index;
        const active = openPopupRef.current.skill ?? openPopupRef.current.file;
        if (active && range.index !== active.triggerIndex + 1 + active.query.length) {
          closePopups();
        }
      });

      // IME 合成期间 Quill 会 batch 更新，ql-blank 不会及时移除，
      // 导致 placeholder 与候选文字重叠；合成开始时先手动隐藏。
      const hidePlaceholder = () => q.root.classList.remove("ql-blank");
      const syncPlaceholder = () => {
        q.root.classList.toggle("ql-blank", !hasComposerContent(q));
      };
      q.on("composition-start", hidePlaceholder);
      q.on("composition-end", syncPlaceholder);

      // 键盘：弹窗打开时先由弹窗消费 ↑↓/←→/Enter/Esc；否则仅无修饰键
      // Enter 发送，带 Shift/Ctrl/Alt/Meta 的 Enter 交给 Quill 换行，
      // IME 合成中的 Enter 不发送。
      const onKeyDown = (e: KeyboardEvent) => {
        if (handlePopupKeyRef.current(e)) return;
        if (
          !e.ctrlKey &&
          !e.metaKey &&
          !e.altKey &&
          (e.key === "/" || e.key === "@")
        ) {
          window.setTimeout(() => detectTriggerRef.current(), 0);
        }
        if (e.key !== "Enter") return;
        if (
          e.isComposing ||
          e.keyCode === 229 ||
          q.composition.isComposing
        ) {
          return;
        }
        if (e.shiftKey || e.ctrlKey || e.altKey || e.metaKey) return;
        e.preventDefault();
        e.stopPropagation();
        submitRef.current();
      };
      // 挂在 Quill 容器（q.root 的父节点）的 capture 阶段：先于 Quill keyboard
      // 模块处理，避免默认 Enter 先插入换行再触发发送。
      el.addEventListener("keydown", onKeyDown, true);

      // 粘贴还原（capture 挂在容器 `el` 上，先于 Quill 自带 paste 处理）：
      // 气泡复制的 chip HTML / 原文标签 / `@xxx` 纯文本，粘回输入框时还原成
      // 技能/专家/文件块，不再留 `@xxx`，也不再残留 `[skill .../]` 元数据。
      // 必须 `stopPropagation` 拦住 Quill 默认插入，否则原文与块会叠加各出现一次
      //（截图里“元数据 + chip 各一段”就是这么来的）。
      const insertParsedSegments = (segs: ComposerSegment[]) => {
        if (segs.length === 0) return;
        const end = Math.max(0, q.getLength() - 1);
        const sel = q.getSelection();
        let idx = Math.min(sel ? sel.index : end, end);
        const len = sel ? sel.length : 0;
        if (len > 0) {
          q.deleteText(idx, len, "user");
        }
        for (const seg of segs) {
          if (seg.type === "text") {
            if (!seg.text) continue;
            q.insertText(idx, seg.text, "user");
            idx += seg.text.length;
            continue;
          }
          if (seg.type === "skill") {
            const opt = skillOptionsRef.current.find(
              (o) => o.skillKey === seg.key || o.name === seg.name,
            );
            const metaDesc =
              typeof seg.meta.description === "string" &&
              (seg.meta.description as string).trim()
                ? ((seg.meta.description as string).trim() as string)
                : undefined;
            const metaOriginRaw = seg.meta.originType;
            const metaOrigin =
              metaOriginRaw === "user-created" ||
              metaOriginRaw === "gildata-official" ||
              metaOriginRaw === "community-shared"
                ? (metaOriginRaw as NonNullable<SkillOption["originType"]>)
                : undefined;
            const metaPath =
              typeof seg.meta.path === "string" && (seg.meta.path as string).trim()
                ? ((seg.meta.path as string).trim() as string)
                : undefined;
            const metaDir =
              typeof seg.meta.dir === "string" && (seg.meta.dir as string).trim()
                ? ((seg.meta.dir as string).trim() as string)
                : undefined;
            q.insertEmbed(
              idx,
              "skill-chip",
              {
                skillKey: seg.key,
                name: seg.name,
                ...(opt?.description ?? metaDesc
                  ? { description: (opt?.description ?? metaDesc) as string }
                  : {}),
                ...(opt?.originType ?? metaOrigin
                  ? {
                      originType: (opt?.originType ?? metaOrigin) as NonNullable<
                        SkillOption["originType"]
                      >,
                    }
                  : {}),
                ...(opt?.missing ? { missing: true } : {}),
                ...(opt?.path ?? metaPath ? { path: (opt?.path ?? metaPath) as string } : {}),
                ...(metaDir ? { dir: metaDir } : {}),
              },
              "user",
            );
            idx += 1;
            q.insertText(idx, " ", "user");
            idx += 1;
            continue;
          }
          if (seg.type === "expert") {
            const opt = expertOptionsRef.current.find(
              (o) => o.skillKey === seg.id || o.name === seg.name,
            );
            const metaPic =
              typeof seg.meta.pictureUrl === "string"
                ? (seg.meta.pictureUrl as string)
                : "";
            const metaInstall =
              typeof seg.meta.installPath === "string" && (seg.meta.installPath as string).trim()
                ? ((seg.meta.installPath as string).trim() as string)
                : undefined;
            const metaAgents =
              typeof seg.meta.agentsMdPath === "string" && (seg.meta.agentsMdPath as string).trim()
                ? ((seg.meta.agentsMdPath as string).trim() as string)
                : undefined;
            q.insertEmbed(
              idx,
              "expert-chip",
              {
                expertId: seg.id || opt?.skillKey || "",
                slug: seg.slug || opt?.slug || "",
                name: seg.name,
                pictureUrl: metaPic || opt?.pictureUrl || opt?.avatarUrl || "",
                ...(opt?.installPath ?? metaInstall
                  ? { installPath: (opt?.installPath ?? metaInstall) as string }
                  : {}),
                ...(opt?.agentsMdPath ?? metaAgents
                  ? { agentsMdPath: (opt?.agentsMdPath ?? metaAgents) as string }
                  : {}),
              },
              "user",
            );
            idx += 1;
            q.insertText(idx, " ", "user");
            idx += 1;
            continue;
          }
          q.insertEmbed(
            idx,
            "file-card",
            {
              path: seg.path,
              name: seg.name,
              ...(seg.meta.isDirectory === true ? { isDirectory: true } : {}),
            },
            "user",
          );
          idx += 1;
          q.insertText(idx, " ", "user");
          idx += 1;
        }
        q.setSelection(idx, 0, "user");
        setHasText(hasComposerContent(q));
      };

      const segmentsFromBubbleHtml = (html: string): ComposerSegment[] | null => {
        try {
          const doc = new DOMParser().parseFromString(html, "text/html");
          const body = doc.body;
          if (!body) return null;
          const out: ComposerSegment[] = [];
          const pushText = (t: string) => {
            if (!t) return;
            const last = out[out.length - 1];
            if (last && last.type === "text") {
              last.text += t;
            } else {
              out.push({ type: "text", text: t });
            }
          };
          const walk = (node: Node): void => {
            if (node.nodeType === 3) {
              pushText((node.textContent ?? "").replace(/ /g, " "));
              return;
            }
            if (node.nodeType !== 1) return;
            const el = node as HTMLElement;
            const cls = el.classList;
            if (cls && cls.contains("ql-skill-chip")) {
              const key = el.getAttribute("data-skill-key") ?? "";
              const name =
                el.getAttribute("data-name") ?? el.textContent?.trim() ?? "";
              if (key && name) {
                const opt = skillOptionsRef.current.find(
                  (o) => o.skillKey === key || o.name === name,
                );
                const desc =
                  opt?.description ??
                  el.getAttribute("data-description") ??
                  el.getAttribute("title") ??
                  "";
                const origin =
                  opt?.originType ?? el.getAttribute("data-origin-type") ?? "";
                const chipPath =
                  el.getAttribute("data-path") ?? opt?.path ?? "";
                const chipDir = el.getAttribute("data-dir") ?? "";
                out.push({
                  type: "skill",
                  key,
                  name,
                  meta: {
                    key,
                    name,
                    ...(desc ? { description: desc } : {}),
                    ...(origin ? { originType: origin } : {}),
                    ...(chipPath ? { path: chipPath } : {}),
                    ...(chipDir ? { dir: chipDir } : {}),
                  },
                });
                return;
              }
              pushText(el.textContent ?? "");
              return;
            }
            if (cls && cls.contains("ql-expert-chip")) {
              const id = el.getAttribute("data-expert-id") ?? "";
              const slug = el.getAttribute("data-slug") ?? "";
              const name =
                el.getAttribute("data-name") ?? el.textContent?.trim() ?? "";
              if ((id || slug) && name) {
                const opt = expertOptionsRef.current.find(
                  (o) => (id && o.skillKey === id) || (name && o.name === name),
                );
                const img = el.querySelector("img");
                const pic =
                  el.getAttribute("data-picture-url") ??
                  img?.getAttribute("src") ??
                  opt?.pictureUrl ??
                  opt?.avatarUrl ??
                  "";
                const installPath =
                  el.getAttribute("data-install-path") ?? opt?.installPath ?? "";
                const agentsMdPath =
                  el.getAttribute("data-agents-md-path") ?? opt?.agentsMdPath ?? "";
                out.push({
                  type: "expert",
                  id: id || opt?.skillKey || "",
                  slug: slug || opt?.slug || "",
                  name,
                  pictureUrl: pic || null,
                  meta: {
                    id: id || opt?.skillKey || "",
                    slug: slug || opt?.slug || "",
                    name,
                    pictureUrl: pic || null,
                    ...(installPath ? { installPath } : {}),
                    ...(agentsMdPath ? { agentsMdPath } : {}),
                  },
                });
                return;
              }
              pushText(el.textContent ?? "");
              return;
            }
            if (cls && cls.contains("ql-file-card")) {
              const path = el.getAttribute("data-path") ?? "";
              const name =
                el.getAttribute("data-name") ?? el.textContent?.trim() ?? "";
              if (path && name) {
                const isDir = el.getAttribute("data-is-directory") === "true";
                out.push({
                  type: "file",
                  path,
                  name,
                  meta: { path, name, ...(isDir ? { isDirectory: true } : {}) },
                });
                return;
              }
              pushText(el.textContent ?? "");
              return;
            }
            if (el.tagName === "BR") {
              pushText("\n");
              return;
            }
            const tag = el.tagName;
            el.childNodes.forEach((child) => walk(child));
            if (tag === "DIV" || tag === "P" || tag === "LI" || tag === "TR") {
              const last = out[out.length - 1];
              if (last && last.type === "text" && !last.text.endsWith("\n")) {
                last.text += "\n";
              }
            }
          };
          body.childNodes.forEach((child) => walk(child));
          if (!out.some((s) => s.type !== "text")) return null;
          return out;
        } catch {
          return null;
        }
      };

      const segmentsFromAtText = (text: string): ComposerSegment[] | null => {
        const re = /(^|[\s ])@([^\s@]+)/g;
        let m: RegExpExecArray | null;
        let last = 0;
        let matched = false;
        const out: ComposerSegment[] = [];
        const pushText = (t: string) => {
          if (!t) return;
          const prev = out[out.length - 1];
          if (prev && prev.type === "text") {
            prev.text += t;
          } else {
            out.push({ type: "text", text: t });
          }
        };
        const stripTrail = (s: string): { name: string; trail: string } => {
          let end = s.length;
          while (end > 0 && ",.;:!?\"'’”）】」>\\])}".includes(s[end - 1] ?? "")) {
            end -= 1;
          }
          if (end < s.length && end > 0) {
            return { name: s.slice(0, end), trail: s.slice(end) };
          }
          return { name: s, trail: "" };
        };
        while ((m = re.exec(text)) !== null) {
          matched = true;
          const prefix = m[1] ?? "";
          const candidateRaw = m[2] ?? "";
          const { name: candidate, trail } = stripTrail(candidateRaw);
          pushText(text.slice(last, m.index) + prefix);
          if (!candidate) {
            pushText(`@${candidateRaw}${trail}`);
            last = m.index + m[0].length;
            continue;
          }
          const skill = skillOptionsRef.current.find(
            (o) => o.name === candidate || o.skillKey === candidate,
          );
          const expert = skill
            ? undefined
            : expertOptionsRef.current.find(
                (o) => o.name === candidate || o.skillKey === candidate,
              );
          const file = skill || expert
            ? undefined
            : fileOptionsRef.current.find(
                (f) =>
                  f.name === candidate ||
                  f.path === candidate ||
                  f.path.endsWith(`/${candidate}`),
              );
          if (skill) {
            out.push({
              type: "skill",
              key: skill.skillKey,
              name: skill.name,
              meta: {
                key: skill.skillKey,
                name: skill.name,
                ...(skill.description ? { description: skill.description } : {}),
                ...(skill.originType ? { originType: skill.originType } : {}),
              },
            });
          } else if (expert) {
            out.push({
              type: "expert",
              id: expert.skillKey,
              slug: expert.slug ?? "",
              name: expert.name,
              pictureUrl: expert.pictureUrl ?? expert.avatarUrl ?? null,
              meta: {
                id: expert.skillKey,
                slug: expert.slug ?? "",
                name: expert.name,
                pictureUrl: expert.pictureUrl ?? expert.avatarUrl ?? null,
              },
            });
          } else if (file) {
            out.push({
              type: "file",
              path: file.path,
              name: file.name,
              meta: {
                path: file.path,
                name: file.name,
                ...(file.isDirectory ? { isDirectory: true } : {}),
              },
            });
          } else {
            // 查不到也去掉 `@` 只留名，避免粘贴后残留 `@xxx`。
            pushText(candidate);
          }
          if (trail) pushText(trail);
          last = m.index + m[0].length;
        }
        if (!matched) return null;
        pushText(text.slice(last));
        return out;
      };

      /** DataTransfer 里是否含真实文件（用于区分「粘贴文件」与「粘贴文本/HTML」）。 */
      const hasTransferFiles = (dt: DataTransfer | null): boolean => {
        if (!dt) return false;
        try {
          const items = dt.items;
          if (items && items.length > 0) {
            for (let i = 0; i < items.length; i += 1) {
              const item = items[i];
              if (item.kind !== "file") continue;
              // 文本/HTML 也可能以 file item 形式出现，跳过后再看 files 兜底。
              if (item.type === "text/plain" || item.type === "text/html") continue;
              return true;
            }
          }
        } catch {
          // ignore，走 files 兜底
        }
        try {
          const files = dt.files;
          if (files && files.length > 0) return true;
        } catch {
          // ignore
        }
        // 兜底：某些来源只在 types 里标 `Files`（items/files 都取不到时仍按文件处理）。
        try {
          const types = dt.types ? Array.from(dt.types) : [];
          if (types.includes("Files")) return true;
        } catch {
          // ignore
        }
        return false;
      };
      /** 粘贴/拖放/系统选择三路共用的插入入口（ref 稳定引用，effect 内不重挂）。 */
      const safeInsertFileInfos = (infos: DesktopPathInfo[]) => {
        insertFileInfosRef.current(infos);
      };
      /** 粘贴文件：壳侧读剪贴板文件列表（WebView2 的 File 没有 path 字段）。 */
      const pasteFilesFromClipboard = async (): Promise<void> => {
        if (!isDesktopShell()) {
          showAttachModal(
            "暂不支持",
            "当前浏览器环境不支持获取本地真实路径，请使用桌面端粘贴或拖入文件",
          );
          return;
        }
        const infos = await readClipboardFiles();
        if (infos.length > 0) {
          safeInsertFileInfos(infos);
          return;
        }
        // 剪贴板里没有「文件」→ 只可能是位图（截图/复制图片）。壳读 PNG/CF_DIB
        // 落盘到 `<工作区>/.agent/tmp/paste-<日期>/`，再把路径当附件插进来。
        const saved = await saveClipboardImage(workspaceCwdRef.current);
        if (saved.ok) {
          safeInsertFileInfos([saved.info]);
          return;
        }
        showAttachModal("无法粘贴", saved.message);
      };

      const onPaste = (e: ClipboardEvent) => {
        const clipboard = e.clipboardData;
        if (!clipboard) return;
        const intercept = () => {
          e.preventDefault();
          e.stopPropagation();
          // 同元素/同阶段可能还有 Quill 的 paste 监听，一并拦住。
          try {
            (e as ClipboardEvent & { stopImmediatePropagation?: () => void }).stopImmediatePropagation?.();
          } catch {
            // ignore
          }
        };
        // 文件优先：不弹系统选择框，直接取剪贴板里的真实路径（壳侧 CF_HDROP）。
        // 不做上传导入，不插相对路径占位；拿不到只提示。
        try {
          if (hasTransferFiles(clipboard)) {
            intercept();
            closePopups();
            void pasteFilesFromClipboard();
            return;
          }
        } catch {
          // ignore，走文本路径
        }
        try {
          const html = clipboard.getData("text/html");
          if (
            html &&
            (html.includes("ql-skill-chip") ||
              html.includes("ql-expert-chip") ||
              html.includes("ql-file-card"))
          ) {
            const segs = segmentsFromBubbleHtml(html);
            if (segs && segs.length > 0) {
              intercept();
              insertParsedSegments(segs);
              closePopups();
              return;
            }
          }
        } catch {
          // 忽略，走纯文本路径。
        }
        let text = "";
        try {
          text =
            clipboard.getData("text/plain") || clipboard.getData("text") || "";
        } catch {
          text = "";
        }
        if (!text) {
          // 截图兜底：个别来源（旧版截图工具/某些输入法）只把位图塞在 html 里，
          // 既没有 file item 也没有纯文本 —— 交给壳统一落盘，别让粘贴「没反应」。
          try {
            const html = clipboard.getData("text/html");
            if (html && /<img/i.test(html)) {
              intercept();
              closePopups();
              void pasteFilesFromClipboard();
            }
          } catch {
            // ignore
          }
          return;
        }
        if (
          text.includes("[skill") ||
          text.includes("[expert") ||
          text.includes("[file")
        ) {
          const parsed = parseComposerSegments(text);
          if (parsed.some((s) => s.type !== "text")) {
            intercept();
            insertParsedSegments(parsed);
            closePopups();
            return;
          }
        }
        if (text.includes("@")) {
          const segs = segmentsFromAtText(text);
          if (segs && segs.length > 0) {
            intercept();
            insertParsedSegments(segs);
            closePopups();
          }
        }
      };
      // capture 挂容器：Quill 的 paste 监听在 root（后代），capture 先到 el，
      // intercept 后不再下发，Quill 收不到也就不会再插一遍原文。
      el.addEventListener("paste", onPaste, true);
      // 拖放：Tauri 在 Windows 上用 wry 自己的 IDropTarget 接管了 WebView2 拖放
      // （SetAllowExternalDrop(false)），页面 HTML5 drop 拿不到可用 DataTransfer，
      // 真实路径只从 `tauri://drag-drop` 事件来（订阅见下面独立的 effect）。
      // 这里只做两件事：拦掉 WebView 默认「用文件导航」的行为；浏览器模式给明确提示。
      const onDragOver = (e: DragEvent) => {
        if (e.dataTransfer && Array.from(e.dataTransfer.types ?? []).includes("Files")) {
          e.preventDefault();
        }
      };
      const onDrop = (e: DragEvent) => {
        const dt = e.dataTransfer;
        if (!dt) return;
        let hasFiles = false;
        try {
          hasFiles = hasTransferFiles(dt);
        } catch {
          hasFiles = false;
        }
        if (!hasFiles) return;
        e.preventDefault();
        e.stopPropagation();
        try {
          (e as DragEvent & { stopImmediatePropagation?: () => void }).stopImmediatePropagation?.();
        } catch {
          // ignore
        }
        closePopups();
        // 桌面端：插入由 `tauri://drag-drop` 事件统一完成，这里不重复插、也不弹选择框。
        // 浏览器端：拿不到真实路径，只提示（不做假实现）。
        if (!isDesktopShell()) {
          showAttachModal(
            "暂不支持",
            "当前浏览器环境不支持获取本地真实路径，请使用桌面端拖入文件",
          );
        }
      };
      el.addEventListener("dragover", onDragOver);
      el.addEventListener("drop", onDrop);

      update();
      return () => {
        el.removeEventListener("drop", onDrop);
        el.removeEventListener("dragover", onDragOver);
        el.removeEventListener("paste", onPaste, true);
        el.removeEventListener("keydown", onKeyDown, true);
        q.off("text-change", update);
        q.off("composition-start", hidePlaceholder);
        q.off("composition-end", syncPlaceholder);
        quillRef.current = null;
        el.innerHTML = "";
      };
      // placeholder 仅在初始化时生效，后续变更不重建编辑器。
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    useEffect(() => {
      quillRef.current?.enable(!disabled && !sending && !running);
    }, [disabled, sending, running]);
    // 桌面外壳拖放：Tauri 在 Windows 上用 wry 自己的 IDropTarget 接管了 WebView2 拖放，
    // 页面 HTML5 drop 拿不到可用 DataTransfer，真实路径只从 `tauri://drag-drop` 来。
    // 不再做落点命中测试：一是全应用没有第二个拖放目标（本输入框是唯一去处），二是
    // 「拖偏一点就没反应」比「拖哪都插进来」更像 bug。Composer 未挂载时 ref 是 no-op。
    useEffect(() => {
      if (!isDesktopShell()) return;
      return onTauriDragDrop((payload) => {
        const paths = payload.paths ?? [];
        if (paths.length === 0) return;
        void readPathsInfo(paths).then((infos) => {
          if (infos.length === 0) return;
          closePopupsRef.current();
          insertFileInfosRef.current(infos);
        });
      });
    }, []);

    // 模型目录（与 ChatView 同源：model/list，采纳服务端默认）。
    const selectedModel = model ?? preferredModel ?? "";

    useEffect(() => {
      let cancelled = false;
      void fetchModels()
        .then((r) => {
          if (cancelled) return;
          const visible = r.items.filter((m) => !m.hidden);
          setModels(visible);
          const def = r.items.find((m) => m.isDefault);
          if (def && !useWebStore.getState().preferredModel) {
            setPreferredModel(def.id);
          }
        })
        .catch(() => undefined);
      return () => {
        cancelled = true;
      };
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    // 工作区切换：清空 @ 文件缓存（下次 @ 重新拉取）。
    useEffect(() => {
      setFileOptions([]);
      closePopups();
    }, [ws?.cwd]); // eslint-disable-line react-hooks/exhaustive-deps

    // 专家目录（输入框下拉只显示已安装且启用：`installedOnly=true`，生产真数据）。
    useEffect(() => {
      let cancelled = false;
      void fetchExpertList({ cwd: ws?.cwd ?? null, installedOnly: true })
        .then((list) => {
          if (cancelled) return;
          const options: SkillOption[] = (list ?? []).map((e) => ({
            skillKey: e.id,
            name: e.expertName,
            description: e.expertBrief || e.expertDesc || e.expertName,
            type: "expert",
            pictureUrl: e.expertPictureUrl,
            slug: e.expertSlug,
            ...(e.installPath ? { installPath: e.installPath } : {}),
            ...(e.agentsMdPath ? { agentsMdPath: e.agentsMdPath } : {}),
          }));
          setExpertOptions(options);
          setExpertItems(
            options.map((option) => ({
              id: option.skillKey,
              label: option.name,
              description: option.description,
              icon: option.pictureUrl
                ? {
                    kind: "image" as const,
                    src: option.pictureUrl,
                    alt: option.name,
                  }
                : { kind: "initial" as const, value: option.name },
            })),
          );
        })
        .catch(() => undefined);
      return () => {
        cancelled = true;
      };
    }, [ws?.cwd]);

    const modelItems: DropdownSelectItem[] = models.map((m) => ({
      id: m.id || m.model,
      label: m.displayName || m.model,
      icon: { kind: "initial" as const, value: m.displayName || m.model, backgroundColor: MODEL_ICON_BG },
    }));
    if (selectedModel && !modelItems.some((it) => it.id === selectedModel)) {
      modelItems.unshift({
        id: selectedModel,
        label: selectedModel,
        icon: { kind: "initial" as const, value: selectedModel, backgroundColor: MODEL_ICON_BG },
      });
    }

    const isBusy = sending || running;
    const canSend = hasText && !disabled && !isBusy;
    const showStop = isBusy && !!onInterrupt;

    /** 统一提示（showConfirmModal，挂载到 body，不压在输入框下）。 */
    function showAttachModal(title: string, message: string) {
      showConfirmModal({
        title,
        message,
        confirmText: "确定",
        showCancelButton: false,
        onConfirm: () => {},
      });
    }

    function basenameOfDialogPath(p: string): string {
      const trimmed = p.replace(/[/\\]+$/, "");
      const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
      return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
    }

    function normalizeDialogPaths(ret: unknown): string[] {
      if (typeof ret === "string") return ret.trim() ? [ret] : [];
      if (Array.isArray(ret)) {
        const out: string[] = [];
        for (const item of ret) {
          if (typeof item === "string" && item.trim()) out.push(item);
        }
        return out;
      }
      return [];
    }

    async function openAttachPaths(kind: "file" | "folder"): Promise<void> {
      if (!isDesktopShell()) {
        showAttachModal("暂不支持", "当前浏览器环境不支持获取本地真实路径，请使用桌面端添加文件/文件夹");
        return;
      }
      const invoke = desktopInvoke();
      if (!invoke) {
        showAttachModal("暂不支持", "当前环境不支持系统文件选择，请使用桌面端添加文件/文件夹");
        return;
      }
      const options =
        kind === "folder"
          ? { directory: true, multiple: true, title: "选择文件夹" }
          : { directory: false, multiple: true, title: "选择文件" };
      let ret: unknown;
      try {
        ret = await invoke("plugin:dialog|open", { options });
      } catch {
        showAttachModal("选择失败", "系统文件选择框打开失败，请重试");
        return;
      }
      const paths = normalizeDialogPaths(ret);
      if (paths.length === 0) return;
      // 系统选择只给路径，末段名与目录标记统一按 kind 判定（不再手写 basename）。
      insertFileInfos(
        paths.map((path) => ({
          path,
          name: basenameOfDialogPath(path),
          isDirectory: kind === "folder",
        })),
      );
    }

    function handleModelChange(value: string) {
      if (!value) return;
      if (onModelChange) {
        onModelChange(value);
      } else {
        setPreferredModel(value);
      }
    }

    const sendBtn = (
      <button
        type="button"
        className={`chat-send-btn${showStop ? " is-stop" : ""}`}
        disabled={showStop ? false : !canSend}
        onClick={() => submitRef.current()}
        aria-label={showStop ? "Stop generation" : "Send message"}
        title={showStop ? "停止" : "发送"}
      >
        {showStop ? <StopIcon /> : <ArrowUpIcon />}
      </button>
    );

    return (
      <div className="app-composer">
        <div className="agent-chat__input">
          <div className="agent-chat__composer">
            <div ref={mountRef} className="app-composer__editor" />
            <div className="agent-chat__toolbar">
              <div className="agent-chat__toolbar-left">
                <DropdownSelect
                  items={modelItems}
                  value={selectedModel}
                  placeholder="选择模型"
                  panelWidth="320px"
                  searchable={false}
                  footerLabel=""
                  onChange={(d) => handleModelChange(d.value)}
                />
                <DropdownSelect
                  items={skillItems}
                  value=""
                  triggerLabel="技能"
                  triggerIcon={{ kind: "node", node: <SkillIcon /> }}
                  searchable={skillItems.length > 0}
                  searchPlaceholder="搜索技能名称"
                  panelWidth="280px"
                  footerLabel="导入技能"
                  onFooterClick={() => navigate("skills")}
                  onOpenChange={(open) => {
                    if (open) refreshSkills();
                  }}
                  onChange={(d) => {
                    if (!d.item) return;
                    const option = skillOptions.find(
                      (item) => item.skillKey === d.item?.id,
                    );
                    insertSkillOption(
                      option ?? {
                        skillKey: d.item.id,
                        name: d.item.label,
                        description: d.item.description,
                      },
                    );
                  }}
                />
                <DropdownSelect
                  items={expertItems}
                  value=""
                  triggerLabel="专家"
                  triggerIcon={{ kind: "node", node: <ExpertIcon /> }}
                  searchable={expertItems.length > 0}
                  searchPlaceholder="搜索专家名称"
                  placement="top"
                  panelMaxHeight="310px"
                  footerLabel=""
                  onChange={(d) => {
                    if (!d.item) return;
                    const option = expertOptions.find(
                      (item) => item.skillKey === d.item?.id,
                    );
                    insertExpertOption(
                      option ?? {
                        skillKey: d.item.id,
                        name: d.item.label,
                        description: d.item.description,
                        type: "expert",
                      },
                    );
                  }}
                />
              </div>
              <div className="agent-chat__toolbar-right">
                <Tooltip
                  content={
                    <div className="composer-attach-menu">
                      <button
                        type="button"
                        className="composer-attach-menu__item"
                        onClick={() => void openAttachPaths("file")}
                      >
                        <AttachIcon />
                        添加文件
                      </button>
                      <button
                        type="button"
                        className="composer-attach-menu__item"
                        onClick={() => void openAttachPaths("folder")}
                      >
                        <FolderIcon size={16} />
                        添加文件夹
                      </button>
                    </div>
                  }
                  allowHover
                  placement="top"
                >
                  <button
                    type="button"
                    className="chat-attach-btn"
                    title="添加附件"
                    aria-label="Upload file"
                  >
                    <AttachIcon />
                  </button>
                </Tooltip>
                {canSend || showStop ? (
                  <Tooltip content={showStop ? "停止" : "发送"} dark placement="top">
                    {sendBtn}
                  </Tooltip>
                ) : (
                  sendBtn
                )}
              </div>
            </div>
          </div>
        </div>
        {skillPopup &&
          createPortal(
            <SkillPopup
              ref={skillPopupRef}
              query={skillPopup.query}
              skills={skillOptions}
              experts={expertOptions}
              position={skillPopup.position}
              onSelect={handleSkillPopupSelect}
            />,
            document.body,
          )}
        {filePopup &&
          createPortal(
            <FilePopup
              ref={filePopupRef}
              query={filePopup.query}
              files={fileOptions}
              loading={filesLoading}
              position={filePopup.position}
              onSelect={handleFilePopupSelect}
            />,
            document.body,
          )}
      </div>
    );
  },
);
