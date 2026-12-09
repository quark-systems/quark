import { enc, req } from "./client";
import type { DecisionOption } from "./decisions";

// Side chats: a second conversation with a Project's coordinator about one thing (a decision,
// issue, worker, pull request or artifact) or nothing in particular. It never enters the main
// conversation; it hands back through a brief the person edits and sends.
export type SideChatAnchorKind = "decision" | "issue" | "worker" | "pull-request" | "artifact";
/** The anchor kind of a comment thread's own chat: it lives with its artifact, not in the Chats list. */
export const COMMENT_THREAD_ANCHOR = "artifact-comment";
export interface SideChatAnchor { kind: SideChatAnchorKind; id: string; title?: string | null }
export type SideChatState = "idle" | "busy" | "failed";
export interface SideChat {
  id: string; project_id: string; title: string; anchor?: SideChatAnchor | null; state: SideChatState;
  harness?: string | null; model?: string | null; error?: string | null; last_line?: string | null;
  archived: boolean; created_at: string; updated_at: string;
}
export type SideChatRole = "user" | "assistant" | "coordinator" | "status";
export interface SideChatSource { kind: string; id?: string | null; title: string; meta?: string | null }
export type SuggestionAction = "answer_decision" | "file_issue" | "remember" | "send_to_coordinator";
export interface SideChatSuggestion { action: SuggestionAction; text: string; decision?: number | null; option?: string | null; title?: string | null }
export interface SideChatMessage {
  id: string; chat_id: string; role: SideChatRole; text: string;
  sources: SideChatSource[]; follow_ups: string[]; suggestions: SideChatSuggestion[];
  brief_id?: string | null; created_at: string;
}
export type BriefIntent = "do" | "context" | "remember" | "decide";
export type BriefState = "draft" | "queued" | "delivered" | "failed" | "withdrawn";
export interface SideChatBrief {
  id: string; chat_id: string; project_id: string; intent: BriefIntent; ask: string;
  because: string[]; still_open: string[]; options: DecisionOption[]; sources: SideChatSource[];
  state: BriefState; update: boolean; outbox_id?: string | null; decision_id?: string | null;
  error?: string | null; sent_at?: string | null; created_at: string;
}
export interface SideChatDetail { chat: SideChat; messages: SideChatMessage[]; briefs: SideChatBrief[] }
export interface NewSideChat { text?: string; anchor?: SideChatAnchor; title?: string; model?: string }
export interface SendBrief { intent: BriefIntent; ask: string; because: string[]; still_open: string[]; options?: DecisionOption[] }

export const INTENT_WORD: Record<BriefIntent, string> = {
  do: "Do this", context: "For context", remember: "Remember", decide: "Needs a decision",
};

export const sideChatsApi = {
  sideChats: (pid: string, archived = false) =>
    req<SideChat[]>("GET", `/v1/projects/${enc(pid)}/side-chats${archived ? "?archived=true" : ""}`),
  startSideChat: (pid: string, c: NewSideChat) => req<SideChat>("POST", `/v1/projects/${enc(pid)}/side-chats`, c),
  sideChat: (id: string) => req<SideChatDetail>("GET", `/v1/side-chats/${enc(id)}`),
  updateSideChat: (id: string, u: { title?: string; archived?: boolean }) => req<SideChat>("PATCH", `/v1/side-chats/${enc(id)}`, u),
  askSideChat: (id: string, text: string) => req<SideChat>("POST", `/v1/side-chats/${enc(id)}/messages`, { text }, true),
  /** The side chat drafts a brief; with `ask`, the draft is written as given (from a suggestion). */
  draftBrief: (id: string, b?: { intent?: BriefIntent; ask?: string }) => req<SideChatBrief>("POST", `/v1/side-chats/${enc(id)}/briefs`, b),
  sendBrief: (id: string, bid: string, b: SendBrief) => req<SideChatBrief>("POST", `/v1/side-chats/${enc(id)}/briefs/${enc(bid)}:send`, b),
  withdrawBrief: (id: string, bid: string) => req<SideChatBrief>("POST", `/v1/side-chats/${enc(id)}/briefs/${enc(bid)}:withdraw`),
};
