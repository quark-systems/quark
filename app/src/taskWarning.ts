// What a task's launch warning says in the app: the fact, in bold, then
// the reason or what to fix. A warning is not a failure — the worker
// started — so it is shown as a warn banner beside the task's state, not
// as its state. It goes when a later launch has no warning, and once the
// task is finished, when no worker runs for it any more.
//
// A retry warning is different: no worker has started, so it does not
// say the worker may pause. The kind travels with the task, never read
// back out of the text.

/** The banner for a task's warning, or null while the task has none. */
export function taskWarning(task: {
  warning?: string | null;
  warning_kind?: "launch" | "retry" | null;
  state?: string;
}): { title: string; body: string } | null {
  const body = task.warning?.trim();
  if (!body) return null;
  if (task.state === "done" || task.state === "failed" || task.state === "cancelled") return null;
  return {
    title: task.warning_kind === "retry" ? "This worker has not started yet." : "This worker may pause.",
    body,
  };
}
