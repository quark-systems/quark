// What Home shows, worked out from what Quark Cloud says: the setup steps and which is next, and
// the short list of things that need an admin. Kept apart from the screen so it is tested on its
// own (homeSteps.test.ts).
import type { SetupStep } from "../ui";
import type { OrgInvitation } from "./api";
import { needsAttention, type ClusterRow } from "./model";

export interface OrgSetup {
  /** The org's GitHub account, once the Quark GitHub App is connected. */
  github: string | null;
  /** An admin has chosen which agents the org allows. */
  agentsChosen: boolean;
  /** How many agents are on. */
  agentsOn: number;
  /** The person looking has an agent of their own connected. */
  myAgent: boolean;
  /** Someone else is in the org or invited. */
  invited: boolean;
  /** An admin chose to invite people later. */
  inviteSkipped?: boolean;
}

type StepId = "org" | "github" | "agents" | "connect" | "invite" | "join" | "project";
export type HomeStep = Omit<SetupStep, "action" | "id"> & { id: StepId; optional?: boolean };

/** Marks the first step that is not done as the one to do now; optional steps never hold the list up. */
function inOrder(steps: (Omit<HomeStep, "state"> & { done: boolean })[]): HomeStep[] {
  let found = false;
  return steps.map(({ done, ...s }) => {
    if (done) return { ...s, state: "done" as const };
    if (found || s.optional) return { ...s, state: "todo" as const };
    found = true;
    return { ...s, state: "current" as const };
  });
}

/** An admin's setup: org, GitHub, agents, their own agent, and (optional) inviting people. */
export function adminSteps(org: string, owner: boolean, s: OrgSetup): HomeStep[] {
  return inOrder([
    { id: "org", title: "Create your org", detail: `${org} · you are ${owner ? "the owner" : "an admin"}`, done: true },
    { id: "github", title: "Connect GitHub", done: !!s.github,
      detail: s.github ? `${s.github} on GitHub` : "Projects clone and open pull requests through the Quark GitHub App." },
    { id: "agents", title: "Allow agents", done: s.agentsChosen && s.agentsOn > 0,
      detail: s.agentsChosen && s.agentsOn > 0 ? `${s.agentsOn} ${s.agentsOn === 1 ? "agent" : "agents"} on`
        : `Turn on the coding agents people in ${org} may use. Everyone connects their own account, so nothing is shared.` },
    { id: "connect", title: "Connect your own agent", done: s.myAgent,
      detail: s.myAgent ? "Your projects can run." : "Connect an allowed agent so your projects can run." },
    { id: "invite", title: "Invite people", optional: true, done: s.invited || !!s.inviteSkipped,
      detail: s.invited ? "People are in or invited." : s.inviteSkipped ? "Skipped for now. Invite people any time on People." : "Optional. Each person connects their own agents." },
  ]);
}

/** A member's first visit: they have joined; they connect an agent, then start a project. */
export function memberSteps(org: string, s: { myAgent: boolean; projects: number }): HomeStep[] {
  return inOrder([
    { id: "join", title: `Join ${org}`, detail: "You are a member.", done: true },
    { id: "connect", title: "Connect an agent", done: s.myAgent,
      detail: s.myAgent ? "Every project of yours uses it." : `Agents do the work in your projects. You connect your own account once, and every project uses it.` },
    { id: "project", title: "Start your first project", done: s.projects > 0,
      detail: "Opens Quark, where you pick a repository and describe the work." },
  ]);
}

/** Setup is over when every step that is not optional is done. */
export function setupDone(steps: HomeStep[]): boolean {
  return steps.every((s) => s.state === "done" || s.optional);
}

export interface Need { id: string; tone: "danger" | "info"; title: string; reason: string; action: string; page: "usage" | "people"; runtime?: string }

/** What needs an admin now: runtimes that can't run, and invitations about to lapse. */
export function adminNeeds(rows: ClusterRow[], invitations: OrgInvitation[], now = Date.now()): Need[] {
  const out: Need[] = rows.filter(needsAttention).map((r) => ({
    id: `runtime-${r.id}`, tone: r.deleting ? "info" as const : "danger" as const, runtime: r.id, page: "usage" as const, action: "See usage",
    title: r.deleting
      ? r.owner === "—" ? "A runtime is being deleted." : `${possessive(r.owner)} runtime is being deleted.`
      : r.owner === "—" ? `A runtime ${r.stateLabel === "Can't wake" ? "can't wake" : "needs attention"}.` : `${possessive(r.owner)} runtime ${r.stateLabel === "Can't wake" ? "can't wake" : "needs attention"}.`,
    reason: r.problem ?? r.stateLabel,
  }));
  const soon = invitations.filter((i) => { const t = Date.parse(i.expires_at); return isFinite(t) && t > now && t - now < 2 * 86_400_000; });
  if (soon.length) {
    out.push({ id: "invitations", tone: "info", page: "people", action: "See invitations",
      title: soon.length === 1 ? "1 invitation expires soon." : `${soon.length} invitations expire soon.`,
      reason: soon.map((i) => i.login ? `@${i.login}` : "A link").slice(0, 3).join(", ") + (soon.length > 3 ? " and more" : "") + (soon.length === 1 ? " has" : " have") + " not joined yet." });
  }
  return out;
}

/** "Leo Marsh's", "Chris'". */
export function possessive(name: string): string {
  return /s$/i.test(name) ? `${name}'` : `${name}'s`;
}
