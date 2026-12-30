// The quiet line in "Why this agent" for how the current worker (or the
// last one, when it has ended) was started with respect to its own
// process list. Only two states say anything: wrapped, and fallback —
// started without it, with the reason below. Off, unknown, missing and
// states this version does not know show nothing: never guess, and
// never say "off" where the API says unknown. A fallback says "A
// worker works the same without one." and nothing about whether the
// worker runs now: the task's state does not say whether its process
// is alive (a process can exit while the task still reads running,
// awaiting recovery), and the task API carries no liveness signal.
// The words promise no protection: an own process list stops
// accidents between workers, not one that means harm.
import type { ProcessOnly } from "./api";

export type ProcessOnlyLine =
  | { kind: "wrapped" }
  | { kind: "fallback"; reason: string | null };

export function processOnlyLine(po: ProcessOnly | null | undefined): ProcessOnlyLine | null {
  if (!po) return null;
  if (po.state === "wrapped") return { kind: "wrapped" };
  if (po.state === "fallback") return { kind: "fallback", reason: po.reason ?? null };
  return null;
}
