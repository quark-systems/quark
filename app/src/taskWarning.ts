// What a task's launch warnings say in the app: the fact, in bold, then
// the reason or what to fix. A warning is not a failure — the worker
// started — so warnings are shown as warn banners beside the task's
// state, not as its state. They go when a later launch has no warning,
// and once the task is finished, when no worker runs for it any more.
//
// Each kind has its own title, decided by the kind field, never read
// back out of the text: a retry warning has no worker yet, and an
// OpenCode worker without Quark's tools is not a worker that may pause.

export type WarningKind = "launch" | "retry" | "opencode_config";

export interface TaskWarningEntry {
  reason: string;
  kind?: WarningKind | null;
}

const TITLES: Record<WarningKind, string> = {
  launch: "This worker may pause.",
  retry: "This worker has not started yet.",
  opencode_config: "This worker may start without Quark's tools.",
};

/** The banners for a task's warnings, or none while it has none. */
export function taskWarnings(task: {
  warnings?: TaskWarningEntry[] | null;
  state?: string;
}): { title: string; body: string }[] {
  if (task.state === "done" || task.state === "failed" || task.state === "cancelled") return [];
  return (task.warnings ?? [])
    .map((w) => ({ title: TITLES[w.kind ?? "launch"], body: w.reason?.trim() ?? "" }))
    .filter((w) => w.body !== "");
}
