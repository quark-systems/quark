// The messages sent to a worker and how far each got: waiting for it, typed into its session, read,
// answered. Read when the worker's message box opens and after each send, then again every few
// seconds while one is still on its way.
import { useCallback, useEffect, useState } from "react";
import { api, TaskMessage } from "./api";
import type { TrailItem } from "./ui";
import { ago } from "./util";

const EVERY_MS = 3_000;
/** A message this old that nothing came back on is left to the worker's own state to explain. */
const FOLLOW_MS = 30 * 60_000;

export const waiting = (list: TaskMessage[]) => list.filter((m) => m.status === "queued");
export const sent = (list: TaskMessage[]) => list.filter((m) => m.status !== "queued");

/** Whether any message may still move on. */
export function onItsWay(list: TaskMessage[], now: number): boolean {
  return list.some((m) => m.status !== "answered" && (m.status === "queued" || !m.sent_at || now - Date.parse(m.sent_at) < FOLLOW_MS));
}

/** Where a message is, in a word, and since when. */
export function reached(m: TaskMessage): { word: string; at?: string | null } {
  switch (m.status) {
    case "queued": return { word: "Waiting", at: m.sent_at };
    case "delivered": return { word: "Sent", at: m.delivered_at };
    case "read": return { word: "Read", at: m.read_at };
    case "answered": return { word: "Answered", at: m.answered_at };
  }
}

/** What happened to one message, step by step. */
export function trailOf(m: TaskMessage): TrailItem[] {
  const step = (title: string, at?: string | null): TrailItem[] => (at ? [{ state: "done", title, when: ago(at) }] : []);
  const next: Partial<Record<TaskMessage["status"], string>> = {
    delivered: "It reads this at its next step", read: "Working on it",
  };
  const now = next[m.status];
  return [...step("Sent", m.delivered_at), ...step("Read", m.read_at), ...step("Answered", m.answered_at),
    ...(now ? [{ state: "busy" as const, title: now }] : [])];
}

/** `tick` reads them again when it changes, such as the task's state. */
export function useSteering(taskId: string, tick?: unknown) {
  const [messages, setMessages] = useState<TaskMessage[]>([]);
  const load = useCallback(() => api.taskMessages(taskId).then(setMessages).catch(() => undefined), [taskId]);
  useEffect(() => { void load(); }, [load, tick]);
  const follow = onItsWay(messages, Date.now());
  useEffect(() => {
    if (!follow) return;
    const t = setInterval(() => { if (!document.hidden) void load(); }, EVERY_MS);
    return () => clearInterval(t);
  }, [follow, load]);
  return { messages, reload: load };
}
