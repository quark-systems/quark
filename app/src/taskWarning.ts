// What a task's launch warning says in the app: the fact, in bold, then
// the reason or what to fix. A warning is not a failure — the worker
// started — so it is shown as a warn banner beside the task's state, not
// as its state. It goes when a later launch has no warning.

/** The banner for a task's warning, or null while the task has none. */
export function taskWarning(task: { warning?: string | null }): { title: string; body: string } | null {
  const body = task.warning?.trim();
  if (!body) return null;
  return { title: "This worker may pause.", body };
}
