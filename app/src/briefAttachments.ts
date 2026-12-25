// Side chat briefs attached to a message box with `@`, one list per box (`key`, as for its draft).
// The list is kept outside the box's component: drafting a brief takes a harness turn, and it
// finishes even when the person looks at another screen meanwhile. Like drafts, what is ready is
// kept in local storage, so it survives quitting the app.
import { useCallback, useSyncExternalStore } from "react";
import { api, type AttachBrief, type SideChat, type SideChatBrief } from "./api";
import { scopedKey } from "./connections";
import { briefToAttach } from "./sideChat";
import { errText } from "./util";

export interface AttachedBrief {
  chatId: string; title: string;
  state: "drafting" | "ready" | "failed";
  error?: string;
  /** Once ready: a draft the person can still edit, or one sent before. */
  brief?: SideChatBrief;
}

const lists = new Map<string, AttachedBrief[]>();
const listeners = new Set<() => void>();
const key_ = (key: string) => scopedKey(`briefs.${key}`);

export function readBriefs(key: string): AttachedBrief[] {
  const k = key_(key);
  let list = lists.get(k);
  if (!list) {
    try { list = JSON.parse(localStorage.getItem(k) ?? "[]") as AttachedBrief[]; } catch { list = []; }
    if (!Array.isArray(list)) list = [];
    lists.set(k, list);
  }
  return list;
}

export function writeBriefs(key: string, list: AttachedBrief[]) {
  const k = key_(key);
  lists.set(k, list);
  const ready = list.filter((b) => b.state === "ready");
  try { if (ready.length) localStorage.setItem(k, JSON.stringify(ready)); else localStorage.removeItem(k); } catch { /* storage unavailable */ }
  for (const l of listeners) l();
}

function patch(key: string, chatId: string, p: Partial<AttachedBrief>) {
  writeBriefs(key, readBriefs(key).map((b) => (b.chatId === chatId ? { ...b, ...p } : b)));
}

/** Attaches a side chat's latest brief, drafting one when it has none or has answered since. */
export async function attachBrief(key: string, c: Pick<SideChat, "id" | "title">): Promise<void> {
  writeBriefs(key, [...readBriefs(key).filter((b) => b.chatId !== c.id), { chatId: c.id, title: c.title, state: "drafting" }]);
  try {
    const d = await api.sideChat(c.id);
    let brief = briefToAttach(d);
    if (!brief) {
      // A draft from before its last answer is out of date.
      for (const b of d.briefs) if (b.state === "draft") await api.withdrawBrief(c.id, b.id);
      brief = await api.draftBrief(c.id);
    }
    patch(key, c.id, { state: "ready", brief });
  } catch (e) {
    patch(key, c.id, { state: "failed", error: errText(e) });
  }
}

/** The briefs as the daemon takes them with a message. */
export function toSend(list: AttachedBrief[]): AttachBrief[] {
  return list.flatMap(({ chatId, brief: b }) => (b ? [{ chat_id: chatId, brief_id: b.id, ask: b.ask, because: b.because, still_open: b.still_open }] : []));
}

export function useBriefs(key: string) {
  const items = useSyncExternalStore(useCallback((l: () => void) => { listeners.add(l); return () => { listeners.delete(l); }; }, []), () => readBriefs(key));
  return {
    items,
    attach: (c: Pick<SideChat, "id" | "title">) => void attachBrief(key, c),
    edit: (chatId: string, brief: SideChatBrief) => patch(key, chatId, { brief }),
    /** Takes it off the message. Its draft stays in the side chat. */
    remove: (chatId: string) => writeBriefs(key, readBriefs(key).filter((b) => b.chatId !== chatId)),
    set: (list: AttachedBrief[]) => writeBriefs(key, list),
    clear: () => writeBriefs(key, []),
  };
}
