// Side chats, kept pure so they are easy to test: cite marks in an answer, a brief's trail, and
// which chats belong to an object. The parts are in `ui/` (CitedAnswer, BriefCard, Trail...), the
// screens in `components/sidechat/`.
import type { SideChat, SideChatAnchor, SideChatBrief, SideChatMessage } from "./api";
import type { PillState } from "./ui/StatePill";
import { scopedKey } from "./connections";

/** `html` with each `[n]` outside code, for `n` from 1 to `count`, drawn as a cite mark. */
export function markCites(html: string, count: number): string {
  if (count < 1) return html;
  let code = 0;
  return html.split(/(<[^>]+>)/).map((part) => {
    if (part.startsWith("<")) {
      if (/^<(code|pre)\b/i.test(part)) code++;
      else if (/^<\/(code|pre)>/i.test(part)) code = Math.max(0, code - 1);
      return part;
    }
    if (code) return part;
    return part.replace(/\[(\d{1,2})\]/g, (m, d) => {
      const n = Number(d);
      return n >= 1 && n <= count ? `<span class="ui-cite" role="note" aria-label="Source ${n}">${n}</span>` : m;
    });
  }).join("");
}

/** A brief's state as a StatePill shows it. */
export function briefPill(b: Pick<SideChatBrief, "state">): { state: PillState; label: string } {
  switch (b.state) {
    case "draft": return { state: "idle", label: "Draft" };
    case "queued": return { state: "queued", label: "Queued" };
    case "delivered": return { state: "done", label: "Delivered" };
    case "failed": return { state: "failed", label: "Not delivered" };
    case "withdrawn": return { state: "idle", label: "Withdrawn" };
  }
}

export interface TrailStep { state: PillState; title: string; when: string }

/** What happened to a brief, oldest first: its status messages. The last one that is not final stays busy. */
export function briefTrail(b: SideChatBrief, messages: SideChatMessage[]): TrailStep[] {
  const steps: TrailStep[] = messages
    .filter((m) => m.brief_id === b.id && (m.role === "status" || m.role === "coordinator"))
    .map((m) => ({
      state: m.role === "coordinator" ? "done" : /^withdrawn/i.test(m.text) ? "idle" : /^queued/i.test(m.text) ? "queued" : "done",
      title: m.role === "coordinator" ? `The coordinator asked: ${m.text}` : m.text,
      when: m.created_at,
    }));
  if (b.state === "failed") steps.push({ state: "failed", title: b.error ? `Not delivered: ${b.error}` : "Not delivered", when: b.sent_at ?? b.created_at });
  return steps;
}

/** A side chat's state as a StatePill shows it. */
export function chatPill(c: Pick<SideChat, "state">): { state: PillState; label: string } {
  return c.state === "busy" ? { state: "busy", label: "Answering" } : c.state === "failed" ? { state: "failed", label: "Failed" } : { state: "idle", label: "Idle" };
}

/** Whether `c` is about `anchor`. Artifacts match by id or slug. */
export function isAbout(c: SideChat, anchor: Pick<SideChatAnchor, "kind" | "id">, alt?: string): boolean {
  return !!c.anchor && c.anchor.kind === anchor.kind && (c.anchor.id === anchor.id || (!!alt && c.anchor.id === alt));
}

/** A Project's side chats about `anchor`, newest first, unarchived. */
export function chatsAbout(all: Record<string, SideChat>, pid: string, anchor: Pick<SideChatAnchor, "kind" | "id">, alt?: string): SideChat[] {
  return Object.values(all)
    .filter((c) => c.project_id === pid && !c.archived && isAbout(c, anchor, alt))
    .sort((a, b) => b.updated_at.localeCompare(a.updated_at));
}

export type ChatGroup = "open" | "attached" | "standalone";

/** The Chats tab's groups: about what is open now, attached to something else, standalone. */
export function groupChats(chats: SideChat[], openAnchors: Array<Pick<SideChatAnchor, "kind" | "id">>): Record<ChatGroup, SideChat[]> {
  const out: Record<ChatGroup, SideChat[]> = { open: [], attached: [], standalone: [] };
  for (const c of [...chats].sort((a, b) => b.updated_at.localeCompare(a.updated_at))) {
    if (!c.anchor) out.standalone.push(c);
    else if (openAnchors.some((a) => isAbout(c, a))) out.open.push(c);
    else out.attached.push(c);
  }
  return out;
}

/** Whether `c` matches a search: title, last line or anchor title. */
export function matchesChat(c: SideChat, q: string): boolean {
  const t = q.trim().toLowerCase();
  if (!t) return true;
  return [c.title, c.last_line, c.anchor?.title].some((s) => s?.toLowerCase().includes(t));
}

/** The text after `/side` in the main composer, or null when it is not a side chat command. */
export function sideCommand(text: string): string | null {
  const m = /^\/side(?:\s+([\s\S]*))?$/.exec(text.trim());
  return m ? (m[1] ?? "").trim() : null;
}

/** A side chat's last read mark, by id, in this browser; a reply after it is unread. */
const readKey = () => scopedKey("sideChatsRead");
function readMarks(): Record<string, string> {
  try { return JSON.parse(localStorage.getItem(readKey()) ?? "{}") ?? {}; } catch { return {}; }
}
export function markChatRead(c: Pick<SideChat, "id" | "updated_at">) {
  try { localStorage.setItem(readKey(), JSON.stringify({ ...readMarks(), [c.id]: c.updated_at })); } catch { /* not remembered */ }
}
export function isUnread(c: Pick<SideChat, "id" | "updated_at" | "state" | "last_line">): boolean {
  if (c.state === "busy" || !c.last_line) return false;
  const seen = readMarks()[c.id];
  return !seen || seen < c.updated_at;
}

/** A brief as the coordinator received it (`brief_message` in quarkd), read back from its message. */
export interface BriefLine {
  chatId: string; title: string; update: boolean; intent: "do" | "context" | "remember" | "decide";
  ask: string; because: string[]; stillOpen: string[];
}

const INTENT_OF: Record<string, BriefLine["intent"]> = { "Do this": "do", "For context": "context", Remember: "remember", "Needs a decision": "decide" };

/** The brief a coordinator message carries, or null when it is not one. */
export function parseBriefMessage(text: string): BriefLine | null {
  const [head, ...rest] = text.split("\n");
  const m = /^(Brief|Update) from side chat (sc[_-][\w-]+) "(.*)"(?: about .*)? \[(Do this|For context|Remember|Needs a decision)\]$/.exec(head ?? "");
  if (!m) return null;
  const out: BriefLine = { chatId: m[2], title: m[3], update: m[1] === "Update", intent: INTENT_OF[m[4]], ask: "", because: [], stillOpen: [] };
  let list: string[] | null = null;
  for (const line of rest) {
    if (line.startsWith("Ask: ")) { out.ask = line.slice(5); list = null; }
    else if (line === "Because:") list = out.because;
    else if (line === "Still open:") list = out.stillOpen;
    else if (line === "Sources:" || line.startsWith("(Ask it for more")) list = null;
    else if (list && line.startsWith("- ")) list.push(line.slice(2));
  }
  return out.ask ? out : null;
}

const BRIEF_HEAD = /^(?:Brief|Update) from side chat sc[_-][\w-]+ ".*"(?: about .*)? \[(?:Do this|For context|Remember|Needs a decision)\]$/gm;

/** A coordinator message with briefs attached: what the person typed, the briefs after it, and the text those came as. */
export function splitBriefs(text: string): { body: string; briefs: BriefLine[]; tail: string } {
  const at = [...text.matchAll(BRIEF_HEAD)].map((m) => m.index);
  const parts = at.map((from, i) => parseBriefMessage(text.slice(from, at[i + 1]).trimEnd()));
  if (!parts.length || parts.some((p) => !p)) return { body: text, briefs: [], tail: "" };
  return { body: text.slice(0, at[0]).trimEnd(), briefs: parts as BriefLine[], tail: text.slice(at[0]) };
}

/** The `@` word being typed at the caret: where it starts and what follows it, or null. Titles hold spaces, so the query may too. */
export function mentionAt(text: string, caret: number): { start: number; query: string } | null {
  const before = text.slice(0, caret);
  const start = before.lastIndexOf("@");
  if (start < 0 || (start > 0 && !/[\s(]/.test(before[start - 1]))) return null;
  const query = before.slice(start + 1);
  return /^\s|\n/.test(query) || query.length > 60 ? null : { start, query };
}

/** What attaching `c` to a message does, for the `@` list. */
export function briefNote(c: Pick<SideChat, "brief_sent_at" | "answers_since_brief">, when: (at: string) => string): string {
  if (!c.brief_sent_at) return "No brief yet · one is drafted when you attach it";
  const n = c.answers_since_brief ?? 0;
  return `Brief sent ${when(c.brief_sent_at)} · ${n ? `${n} new ${n === 1 ? "answer" : "answers"}, an update is drafted` : "up to date"}`;
}

/**
 * The brief to attach from a side chat, when it needs no drafting: an unsent draft, or the last one
 * sent, as long as the chat has not answered since it was drafted. Null when one has to be drafted.
 */
export function briefToAttach(d: { messages: SideChatMessage[]; briefs: SideChatBrief[] }): SideChatBrief | null {
  const answered = d.messages.filter((m) => m.role === "assistant").at(-1)?.created_at ?? "";
  const draft = d.briefs.filter((b) => b.state === "draft").at(-1);
  if (draft && draft.created_at >= answered) return draft;
  const sent = d.briefs.filter((b) => b.sent_at && (b.state === "queued" || b.state === "delivered"))
    .sort((a, b) => a.created_at.localeCompare(b.created_at)).at(-1);
  return sent && sent.created_at >= answered ? sent : null;
}
