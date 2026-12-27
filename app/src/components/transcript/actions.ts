// Coordinator steps that change the Project rather than read it: starting a
// worker, asking the person a question and publishing to the library. The coordinator chat shows these as
// cards that stay visible when the rest of the work folds. firstmate's
// coordinator runs scripts, so its steps are recognized from the command it
// ran; the native coordinator's questions are its `ask_user` tool calls.
import type { DecisionOption } from "../../api";
import type { Step } from "./turns";
import { parsePublished } from "../../artifacts";
import { parseProposed, parseTransfer, type ProposedSplit, type ProposedTransfer } from "../../splitPlan";

/** A question the native coordinator filed with `ask_user`, as it asked it. */
export interface AskAction {
  kind: "ask";
  key?: string;
  question: string;
  context?: string;
  options: DecisionOption[];
  recommended?: string;
  /** The decision's number (`D-<n>`), from the tool's reply. */
  number?: number;
}

/** An artifact the coordinator published with `publish_artifact`. */
export interface ArtifactAction { kind: "artifact"; slug: string; title: string; version: number }

/** A plan to split the Project that the coordinator wrote with `propose_split`. */
export interface SplitAction extends ProposedSplit { kind: "split" }

/** A plan to hand work to another project, or to merge into it, written with `propose_transfer`. */
export interface TransferAction extends ProposedTransfer { kind: "transfer" }

export type CoordinatorAction =
  | SplitAction
  | TransferAction
  | ArtifactAction
  | { kind: "spawn"; task: string; role: "worker" | "scout" | "second mate"; relaunch: boolean }
  | { kind: "decision"; task: string; reason?: string }
  | AskAction;

const SPAWN = /(?:^|[\s;&|/"'(])fm-spawn\.sh\s+([A-Za-z0-9][\w.-]*)([^\n;&|]*)/;
const HOLD = /(?:^|[\s;&|/"'(])fm-captain-hold\.sh\s+hold\s+([A-Za-z0-9][\w.-]*)([^\n;&|]*)/;
const REASON = /--reason(?:=|\s+)(?:"((?:[^"\\]|\\.)*)"|'([^']*)'|(\S+))/;

/** What a coordinator step did to the Project, or null for an ordinary step or one that failed. */
export function coordinatorAction(step: Step): CoordinatorAction | null {
  if (step.status === "error" || !step.call) return null;
  const kiro = kiroMcpCall(step.call.tool_name, step.call.text);
  const name = kiro?.name ?? step.call.tool_name;
  if (isAskUser(name)) return askAction(step, kiro?.input);
  if (isTool(name, "publish_artifact")) return artifactAction(step);
  if (isTool(name, "propose_split")) {
    const p = parseProposed(step.result?.text);
    return p && { kind: "split", ...p };
  }
  if (isTool(name, "propose_transfer")) {
    const p = parseTransfer(step.result?.text);
    return p && { kind: "transfer", ...p };
  }
  const tool = step.call.tool;
  if (tool && tool.kind !== "shell") return null;
  const command = tool?.command ?? commandFromInput(step.call.text);
  if (!command) return null;

  const spawn = SPAWN.exec(command);
  if (spawn) {
    const args = spawn[2];
    const role = /\s--scout\b/.test(args) ? "scout" : /\s--secondmate\b/.test(args) ? "second mate" : "worker";
    return { kind: "spawn", task: spawn[1], role, relaunch: /\s--relaunch\b/.test(args) };
  }
  const hold = HOLD.exec(command);
  if (hold) {
    const r = REASON.exec(hold[2]);
    const reason = r ? (r[1]?.replace(/\\(.)/g, "$1") ?? r[2] ?? r[3]) : undefined;
    return { kind: "decision", task: hold[1], reason: reason?.trim() || undefined };
  }
  return null;
}

/** `ask_user` on the coordinator's MCP server (`mcp__quark-coordinator__ask_user` in Claude Code). */
function isAskUser(name: string | null | undefined): boolean {
  return !!name && (name === "ask_user" || /^mcp__quark-coordinator__ask_user$/.test(name));
}

function isTool(name: string | null | undefined, tool: string): boolean {
  return !!name && (name === tool || name === `mcp__quark-coordinator__${tool}`);
}

function artifactAction(step: Step): ArtifactAction | null {
  const p = parsePublished(step.result?.text);
  return p ? { kind: "artifact", slug: p.slug, title: p.title, version: p.version } : null;
}

/**
 * An MCP call Kiro recorded as its generic `tool_call` tool, `{"tool_id": "tool::<server>::<tool>",
 * "arguments": {...}}`: its `mcp__<server>__<tool>` name and arguments. quarkd unwraps these
 * itself now; this reads the entries it stored before it did.
 */
function kiroMcpCall(name: string | null | undefined, text: string): { name: string; input: Record<string, unknown> } | null {
  if (name !== "tool_call") return null;
  const v = parseObject(text);
  const id = typeof v?.tool_id === "string" ? v.tool_id.replace(/^tool::/, "") : "";
  const [server, tool] = id.split("::");
  const input = v?.arguments;
  if (!server || !tool || !input || typeof input !== "object") return null;
  return { name: `mcp__${server}__${tool}`, input: input as Record<string, unknown> };
}

function parseObject(text: string): Record<string, unknown> | null {
  try {
    const v: unknown = JSON.parse(text);
    return v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function askAction(step: Step, given?: Record<string, unknown>): AskAction | null {
  const input = given ?? parseObject(step.call!.text);
  if (!input) return null;
  const text = (k: string) => (typeof input[k] === "string" && (input[k] as string).trim() ? (input[k] as string).trim() : undefined);
  const question = text("question");
  if (!question) return null;
  const options = (Array.isArray(input.options) ? input.options : []).flatMap((o): DecisionOption[] => {
    if (typeof o === "string") return o.trim() ? [{ label: o.trim() }] : [];
    const { label, consequence } = (o ?? {}) as { label?: unknown; consequence?: unknown };
    return typeof label === "string" && label.trim()
      ? [{ label: label.trim(), consequence: typeof consequence === "string" ? consequence : undefined }] : [];
  });
  // "Asked the user (decision 12). ..." in coordinator_hands.rs.
  const n = /\(decision (\d+)\)/.exec(step.result?.text ?? "");
  return {
    kind: "ask", key: text("key"), question, context: text("context"), options,
    recommended: text("recommended"), number: n ? Number(n[1]) : undefined,
  };
}

/** The command of a shell call recorded before the daemon summarized tools: raw text or `{"command": ...}`. */
function commandFromInput(text: string): string | null {
  const t = text.trim();
  if (!t.startsWith("{")) return t || null;
  try {
    const v = JSON.parse(t) as { command?: unknown; cmd?: unknown };
    const c = v.command ?? v.cmd;
    return typeof c === "string" ? c : Array.isArray(c) ? c.join(" ") : null;
  } catch {
    return null;
  }
}

/** "Started worker", "Relaunched scout", "Asked you to decide": the card's heading, before the task name. */
export function actionTitle(a: CoordinatorAction): string {
  if (a.kind === "decision" || a.kind === "ask") return "Asked you to decide";
  if (a.kind === "split") return "Wrote a plan to split the project";
  if (a.kind === "transfer") return a.merge ? "Wrote a plan to merge the project" : "Wrote a plan to hand work over";
  if (a.kind === "artifact") return a.version > 1 ? `Published version ${a.version}` : "Added to the library";
  return `${a.relaunch ? "Relaunched" : "Started"} ${a.role}`;
}
