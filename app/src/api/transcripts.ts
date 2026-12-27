// Coordinator chat and worker transcripts.

import type { AttachBrief } from "./sideChats";
import { enc, req } from "./client";
import type { AgentConfig } from "./projects";
import type { CompactionSettings } from "./settings";

/**
 * `compaction`: the harness compacted the conversation here; `text` says who and at what size, and
 * `compaction` the same as data. `compaction_summary`: the summary it left, as Markdown, right after.
 * `notice`: something Quark says about the conversation, not part of it.
 */
export type TranscriptRole = "user" | "assistant" | "thinking" | "tool_call" | "tool_result" | "compaction" | "compaction_summary" | "notice";
/** What the harness's log recorded about a compaction; fields it does not record are absent. */
export interface CompactionInfo {
  /** The harness by its display name: "Claude Code", "Kiro". */
  harness: string;
  trigger?: "auto" | "manual";
  tokens_before?: number;
  tokens_after?: number;
  /** Log entries the summary replaced, for a harness that counts those rather than tokens (Kiro). */
  messages_before?: number;
}
export type ToolKind = "read" | "edit" | "write" | "shell" | "search" | "web" | "agent" | "plan" | "other";
export interface ToolDiffLine { kind: "add" | "del" | "context"; text: string }
/** A readable summary of a tool call, from the daemon. */
export interface ToolInfo {
  kind: ToolKind; title: string; path?: string; command?: string; query?: string;
  additions?: number; deletions?: number; diff?: ToolDiffLine[];
}
export interface TranscriptEntry {
  role: TranscriptRole; text: string; tool_name?: string | null; tool_call_id?: string | null;
  is_error: boolean; truncated: boolean; ts?: string | null;
  /** On `tool_call` entries; absent on entries recorded before the daemon summarized tools. */
  tool?: ToolInfo;
  /** The harness ended its turn here (an `assistant` entry with empty text); absent otherwise. */
  turn_end?: boolean;
  /** On `compaction` entries. */
  compaction?: CompactionInfo;
}
/** A transcript entry with its id: the `seq` of the event that carried it. */
export interface TranscriptItem extends TranscriptEntry {
  id: number;
  /** The sent message this user entry records (`OutboxMessage.id`), when the daemon recorded it. */
  message_id?: string;
}
/** Where a message sent to a coordinator is (`OutboxState` in quarkd). */
export type OutboxState = "queued" | "sending" | "sent" | "unconfirmed" | "failed" | "cancelled";
/** A message sent to a coordinator, recorded by the daemon (`coordinator.outbox` events). */
export interface OutboxMessage {
  id: string; coordinator_id: string; text: string; state: OutboxState;
  error?: string | null;
  /** The transcript entry recording it, once typed in. */
  entry_id?: number | null;
  created_at: string; updated_at: string;
}
/** What the user asks a coordinator for with one control (`CoordinatorCommand` in quarkd). */
export type CoordinatorCommand = "catch_up" | "status_report" | "wrap_up";
export interface MessageAccepted {
  coordinator_id: string; confirmed: boolean; accepted_at: string;
  /** The command that ran, when the message was one: a catch up with nothing to recap from runs as a status report. */
  command?: CoordinatorCommand;
  /** The sent message's id; absent for a command, and from daemons before the outbox. */
  message_id?: string;
  /** `queued` when it waits for the coordinator's turn to end. */
  state?: OutboxState;
}

/** Where a compaction Quark started is: a wrap up first, then the harness's `/compact`. */
export type CompactionPhase = "idle" | "wrapping_up" | "compacting";
/** A coordinator's agent and how full its context is (`GET /v1/coordinators/{id}/context`). */
export interface CoordinatorContext {
  coordinator_id: string;
  agent_config?: AgentConfig | null;
  /** The model its session log names, when it differs from or fills in the configured one. */
  model_seen?: string | null;
  /** Tokens in context when its last turn ended; absent before the first turn and right after a compaction. */
  context_tokens?: number | null;
  /** The model's context window, when the daemon knows it. */
  window_tokens?: number | null;
  measured_at?: string | null;
  compaction: CompactionSettings;
  /** The context size it compacts at (`at_percent` of the window); absent when automatic compaction is off. */
  compact_at_tokens?: number | null;
  compacting: CompactionPhase;
  /** When the phase in `compacting` began, while it is not idle. */
  compacting_since?: string | null;
  last_compaction?: { at?: string | null; text: string } | null;
  /** Its latest change of agent, under way or finished. */
  switch?: CoordinatorSwitch | null;
}

/** How a change of agent carries the conversation over: the same session, or a handoff brief. */
export type SwitchKind = "resume" | "handoff";
export type SwitchState = "requested" | "wrapping_up" | "switching" | "starting" | "briefing" | "done" | "failed";

/** A change of the coordinator's harness, model, effort or pool (`PUT /v1/coordinators/{id}/agent`). */
export interface CoordinatorSwitch {
  id: string;
  project_id: string;
  from?: AgentConfig | null;
  to: AgentConfig;
  kind: SwitchKind;
  state: SwitchState;
  brief?: string | null;
  error?: string | null;
  requested_at: string;
  updated_at: string;
}

/**
 * Whether a worker's transcript can be read: `unsupported` when Quark cannot read what its harness's
 * agents say at all, `unreadable` when it could not read this worker's conversation just now.
 */
export type TranscriptAvailability = "available" | "unsupported" | "unreadable";

export const transcriptsApi = {
  chat: (cid: string) => req<TranscriptItem[]>("GET", `/v1/coordinators/${enc(cid)}/messages?limit=1000`),
  /** `queue`: hold it while the coordinator works, editable and cancellable, until its turn ends. `briefs`: side chat briefs it carries after the text. */
  sendChat: (cid: string, text: string, queue = false, briefs: AttachBrief[] = []) =>
    req<MessageAccepted | undefined>("POST", `/v1/coordinators/${enc(cid)}/messages`, { text, ...(queue ? { queue } : {}), ...(briefs.length ? { briefs } : {}) }, true),
  outbox: (cid: string) => req<OutboxMessage[]>("GET", `/v1/coordinators/${enc(cid)}/outbox`),
  editQueued: (cid: string, mid: string, text: string) =>
    req<OutboxMessage>("PATCH", `/v1/coordinators/${enc(cid)}/messages/${enc(mid)}`, { text }),
  cancelQueued: (cid: string, mid: string) => req<OutboxMessage>("DELETE", `/v1/coordinators/${enc(cid)}/messages/${enc(mid)}`),
  /** Type a queued message in now, or try a failed one again. */
  sendQueuedNow: (cid: string, mid: string) => req<OutboxMessage>("POST", `/v1/coordinators/${enc(cid)}/messages/${enc(mid)}:send`),
  runCommand: (cid: string, command: CoordinatorCommand) => req<MessageAccepted | undefined>("POST", `/v1/coordinators/${enc(cid)}:run`, { command }),
  coordinatorContext: (cid: string) => req<CoordinatorContext>("GET", `/v1/coordinators/${enc(cid)}/context`),
  compactCoordinator: (cid: string) => req<MessageAccepted | undefined>("POST", `/v1/coordinators/${enc(cid)}:compact`),
  interruptCoordinator: (cid: string) => req<MessageAccepted | undefined>("POST", `/v1/coordinators/${enc(cid)}:interrupt`),
  /** Restarts the coordinator in the same conversation, for a session that stopped taking input. */
  restartCoordinator: (cid: string) => req<CoordinatorSwitch | undefined>("POST", `/v1/coordinators/${enc(cid)}:restart`),
  switchCoordinatorAgent: (cid: string, agent: AgentConfig) => req<CoordinatorSwitch | undefined>("PUT", `/v1/coordinators/${enc(cid)}/agent`, agent),
  transcript: (id: string) => req<TranscriptItem[]>("GET", `/v1/tasks/${enc(id)}/transcript?limit=${TRANSCRIPT_PAGE}`),
  transcriptStatus: (id: string) => req<{ availability: TranscriptAvailability }>("GET", `/v1/tasks/${enc(id)}/transcript/status`),
  /** Up to a page of a worker's transcript entries after `after`, oldest first. */
  transcriptPage: (id: string, after: number) =>
    req<TranscriptItem[]>("GET", `/v1/tasks/${enc(id)}/transcript?after=${after}&limit=${TRANSCRIPT_PAGE}`),
};

/** The most transcript entries quarkd returns in one read. */
export const TRANSCRIPT_PAGE = 1000;
