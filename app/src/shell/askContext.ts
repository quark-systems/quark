// What you are looking at, for the boxes that ask about it: the dock and the quick ask. Both start a
// side chat about it; the dock can also send the coordinator a message that names it.
import { useEffect, useMemo, useState } from "react";
import type { SideChatAnchor } from "../api";
import { artifactBySlug } from "../artifacts";
import { useBeadNames } from "../beadNames";
import { href, Route, useRoute } from "../nav";
import { aboutLine } from "../objectRefs";
import { onNewSignin, useStore } from "../store";
import { useShowHidden } from "./reveal";

export interface DockContext {
  projectId: string | null;
  /** Whether the route itself names the project; otherwise you pick one. */
  pinned: boolean;
  about: string | null; link: string | null;
  /** The same thing as a side chat is attached to it. */
  anchor: SideChatAnchor | null;
}

type Lookup = {
  tasks: Record<string, { project_id: string; title: string }>;
  reviewers?: Record<string, { project_id: string; title: string }>;
  pullRequests: Record<string, { project_id: string; title?: string | null; repo: string; number: number }>;
  decisions: Record<string, { project_id: string; question: string }>;
  /** The route's Project's issues by id. */
  issues?: Record<string, { title: string }>;
  /** The title of the artifact with this slug in a Project. */
  artifact?: (project: string, slug: string) => string | undefined;
};

/** The project and the thing a route shows, which what you ask carries as context. */
export function dockContext(route: Route, s: Lookup, fallbackProject: string | null): DockContext {
  const at = (projectId: string | undefined, kind?: SideChatAnchor["kind"], id?: string, about?: string | null): DockContext =>
    !projectId ? { projectId: fallbackProject, pinned: false, about: null, link: null, anchor: null }
      : kind && id && about ? { projectId, pinned: true, about, link: href(route), anchor: { kind, id, title: about } }
      : { projectId, pinned: true, about: null, link: null, anchor: null };
  // The audit log carries sign-in ids and emails: it never becomes the
  // about/link/anchor of a side chat or coordinator message.
  if (route.name === "auditlog") return at(undefined);
  if (route.name === "project") return at(route.id);
  if (route.name === "task") { const t = s.tasks[route.id] ?? s.reviewers?.[route.id]; return at(t?.project_id, "worker", route.id, t?.title); }
  if (route.name === "pr" || (route.name === "pulls" && route.id)) { const p = s.pullRequests[route.id!]; return at(p?.project_id, "pull-request", route.id, p ? p.title ?? `${p.repo}#${p.number}` : null); }
  if ((route.name === "inbox" || route.name === "decisions") && route.id) { const d = s.decisions[route.id]; return at(d?.project_id, "decision", route.id, d?.question); }
  if (route.name === "issues" && route.id) return at(route.project, "issue", route.id, s.issues?.[route.id]?.title);
  if ((route.name === "artifact" || route.name === "library") && route.slug) return at(route.project, "artifact", route.slug, s.artifact?.(route.project, route.slug));
  if ("project" in route && typeof route.project === "string") return at(route.project);
  return at(undefined);
}

/** The text sent to the coordinator: the message, with what it is about on a first line the coordinator can follow. */
export function dockMessage(text: string, ctx: Pick<DockContext, "about" | "link">): string {
  return ctx.about && ctx.link ? `${aboutLine({ title: ctx.about, link: ctx.link })}\n${text}` : text;
}

const isMac = typeof navigator !== "undefined" && /mac/i.test(navigator.platform);
/** The shortcut modifier as shown in key hints. */
export const MOD = isMac ? "⌘" : "Ctrl+";
/** The same with Shift, as in ⌘⇧K. */
export const SHIFT = isMac ? "⌘⇧" : "Ctrl+Shift+";

// The last project you opened, so app-level screens ask in it.
let lastProject: string | null = null;
onNewSignin(() => { lastProject = null; });

/** What is on screen now, the project a question goes to, and the ones it could go to instead. */
export function useAskContext() {
  const route = useRoute();
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);
  const reviewers = useStore((s) => s.reviewers);
  const pullRequests = useStore((s) => s.pullRequests);
  const decisions = useStore((s) => s.decisions);
  const artifacts = useStore((s) => s.artifacts);
  const issues = useBeadNames(route.name === "issues" && route.id ? route.project : null);
  const showHidden = useShowHidden();
  const sorted = useMemo(() => Object.values(projects).filter((p) => !p.archived_at && (!p.hidden || showHidden)).sort((a, b) => a.name.localeCompare(b.name)), [projects, showHidden]);
  const fallback = lastProject && projects[lastProject] ? lastProject : sorted[0]?.id ?? null;
  const ctx = dockContext(route, { tasks, reviewers, pullRequests, decisions, issues, artifact: (p, slug) => artifactBySlug(artifacts, p, slug)?.title }, fallback);
  const [picked, setPicked] = useState<string | null>(null);
  const projectId = ctx.pinned ? ctx.projectId : picked && projects[picked] ? picked : ctx.projectId;
  useEffect(() => { if (ctx.pinned) lastProject = ctx.projectId; }, [ctx.pinned, ctx.projectId]);
  return { ctx, projectId, projects: sorted, setPicked };
}
