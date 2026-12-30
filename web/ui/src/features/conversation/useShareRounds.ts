// 分享轮次配对（对标源 `chat-standalone.ts#computeShareRounds` + `grouped-render/message.ts` 清洗）。
// 只收 user + agent：thinking/tool/sys/cron 噪音不进图；两侧全过 stripComposerTags。
// 每轮只取发送对话最终结论（最后一条 user）+ 回复对话最终结论（最后一条 agent），中间追问/草稿不进图。
import { useMemo } from "react";
import type { ChatMsg } from "../../api/items";
import { stripComposerTags } from "../../shared/lib/composerTags";
import { toMediaUrl } from "../../shared/lib/mediaUrl";
import type { ShareRoundInput } from "../../entities/share/types";

const SIDE_TEXT_BUDGET = 8_000;

export interface ShareRound extends ShareRoundInput {
  index: number;
  preview: string;
}

function cleanShareLine(text: string): string {
  const lines = (text ?? "").split(/\r?\n/);
  const kept: string[] = [];
  for (const line of lines) {
    const t = line.trim();
    if (!t) {
      kept.push("");
      continue;
    }
    if (t.startsWith("[media attached:")) continue;
    if (/^NO_REPLY$/i.test(t)) continue;
    if (/^<\/?monitor-result\b/i.test(t)) continue;
    if (/^\[?\d+\]?\(source:[^)]+\)$/i.test(t)) continue;
    kept.push(line);
  }
  return kept.join("\n").replace(/[ \t]{2,}/g, " ").trim();
}

function cleanSide(raw: string): string {
  const stripped = stripComposerTags(raw ?? "");
  const cleaned = cleanShareLine(stripped);
  const t = cleaned.trim();
  if (t.length <= SIDE_TEXT_BUDGET) return t;
  return `${t.slice(0, SIDE_TEXT_BUDGET)}\n\n…（内容过长已截断）`;
}

function pickImageSrc(raw: string | undefined | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith("blob:")) return null;
  const url = toMediaUrl(trimmed);
  if (!url) return null;
  if (url.startsWith("/")) return `${window.location.origin}${url}`;
  return url;
}

function collectImages(msgs: ChatMsg[]): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const m of msgs) {
    for (const img of m.images ?? []) {
      const src = pickImageSrc(img.src);
      if (src && !seen.has(src)) {
        seen.add(src);
        out.push(src);
      }
      if (out.length >= 10) return out;
    }
  }
  return out;
}

export function msgsToShareInput(msgs: ChatMsg[]): ShareRoundInput & { preview: string } {
  const userMsgs = msgs.filter((m) => m.role === "user");
  const assistantMsgs = msgs.filter((m) => m.role === "agent");
  // 只取最终结论：最后一条发送对话 + 最后一条回复对话。
  const lastUser = userMsgs.length > 0 ? userMsgs[userMsgs.length - 1] : undefined;
  const lastAgent = assistantMsgs.length > 0 ? assistantMsgs[assistantMsgs.length - 1] : undefined;
  const userText = cleanSide(lastUser?.text ?? "");
  const assistantText = cleanSide(lastAgent?.text ?? "");
  const userImages = lastUser ? collectImages([lastUser]) : [];
  const assistantImages = lastAgent ? collectImages([lastAgent]) : [];
  const preview = cleanSide(lastUser?.text ?? lastAgent?.text ?? "").slice(0, 60);
  return { userText, assistantText, userImages, assistantImages, preview };
}

export function computeShareRounds(messages: ChatMsg[]): ShareRound[] {
  const groups: ChatMsg[][] = [];
  let current: ChatMsg[] = [];
  for (const m of messages) {
    if ((m.role === "user" || m.cronRun) && current.length > 0) {
      groups.push(current);
      current = [];
    }
    current.push(m);
  }
  if (current.length > 0) groups.push(current);

  const rounds: ShareRound[] = [];
  groups.forEach((groupMsgs, index) => {
    const input = msgsToShareInput(groupMsgs);
    if (!input.userText && !input.assistantText) return;
    rounds.push({ index, ...input });
  });
  return rounds;
}

export function useShareRounds(messages: ChatMsg[]): ShareRound[] {
  const signature = useMemo(() => messages.map((m) => m.key).join("|"), [messages]);
  return useMemo(
    // eslint-disable-next-line react-hooks/exhaustive-deps
    () => computeShareRounds(messages),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [signature],
  );
}
