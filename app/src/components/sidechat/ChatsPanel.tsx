// The project panel's Chats tab: every side chat in the Project, grouped (about what's open,
// attached to something else, standalone), with search and the archived ones behind a switch.
// Also the Discuss button that starts or opens a side chat about an object.
import React, { useEffect, useMemo, useState } from "react";
import { api, ApiError, type SideChat, type SideChatAnchor } from "../../api";
import { go, href } from "../../nav";
import { loadSideChats, putSideChat, useStore } from "../../store";
import { ago } from "../../util";
import { useLabels } from "../../persona";
import { Button, ChatRow, DiscussButton, SearchBox, SectionLabel, SegmentedControl } from "../../ui";
import { chatsAbout, groupChats, isUnread, matchesChat, type ChatGroup } from "../../sideChat";

/** Loads the Project's side chats once; events keep them current. */
export function useSideChats(pid: string): SideChat[] {
  const loaded = useStore((s) => !!s.sideChatsLoaded[pid]);
  const all = useStore((s) => s.sideChats);
  useEffect(() => { if (!loaded) void loadSideChats(pid).catch(() => undefined); }, [pid, loaded]);
  return useMemo(() => Object.values(all).filter((c) => c.project_id === pid), [all, pid]);
}

/** Opens a side chat in the Agents tab's project panel. */
export function openChat(pid: string, id: string) {
  go({ name: "sidechat", project: pid, chat: id });
}

/** Starts a side chat (about `anchor`, with a first question `text`) and opens it. */
export async function startChat(pid: string, anchor?: SideChatAnchor, text?: string): Promise<SideChat> {
  const c = await api.startSideChat(pid, { anchor, text: text || undefined });
  putSideChat(c);
  openChat(pid, c.id);
  return c;
}

const GROUP_LABEL: Record<ChatGroup, string> = { open: "About what's open", attached: "Attached", standalone: "Standalone" };

export function ChatsPanel({ pid, current, openAnchors }: {
  pid: string; current?: string; openAnchors: Array<Pick<SideChatAnchor, "kind" | "id">>;
}) {
  const chats = useSideChats(pid);
  const l = useLabels(pid);
  const [q, setQ] = useState("");
  const [shown, setShown] = useState<"open" | "archived">("open");
  const [err, setErr] = useState<string | null>(null);
  const list = chats.filter((c) => (shown === "archived") === c.archived && matchesChat(c, q));
  const groups = groupChats(list, openAnchors);
  const start = async () => {
    setErr(null);
    try { await startChat(pid); } catch (e) { setErr(e instanceof ApiError || e instanceof Error ? e.message : String(e)); }
  };
  return (
    <div className="flex flex-col gap-3 p-3" data-testid="panel-chats">
      <div className="flex items-center gap-2">
        <SegmentedControl label="Which side chats" value={shown} onChange={setShown} testid="chats-shown"
          segments={[{ value: "open", label: "Open" }, { value: "archived", label: "Archived" }]} />
        <span className="ml-auto" />
        <Button kind="secondary" onClick={() => void start()} data-testid="new-side-chat">New side chat</Button>
      </div>
      <SearchBox value={q} onChange={setQ} label="Search side chats" placeholder="Search side chats" testid="chats-search" />
      {err && <p className="m-0 text-s text-danger-fg" role="alert">{err}</p>}
      {(Object.keys(GROUP_LABEL) as ChatGroup[]).filter((g) => groups[g].length).map((g) => (
        <section key={g} className="flex flex-col gap-0.5" data-testid={`chats-group-${g}`}>
          <SectionLabel>{GROUP_LABEL[g]}</SectionLabel>
          {groups[g].map((c) => (
            <ChatRow key={c.id} anchor={c.anchor?.kind} title={c.title} selected={c.id === current}
              last={c.state === "busy" ? "Answering…" : c.last_line ?? (c.anchor?.title ? `About ${c.anchor.title}` : undefined)}
              when={ago(c.updated_at)} unread={c.id !== current && isUnread(c)} href={href({ name: "sidechat", project: pid, chat: c.id })} />
          ))}
        </section>
      ))}
      {!list.length && (
        <p className="since-none">
          {q ? "No side chats match." : shown === "archived" ? "No archived side chats."
            : `No side chats yet. Press Discuss on a decision, issue, ${l.role("worker")} or pull request, or start one here, to talk something through without interrupting the ${l.role("coordinator")}.`}
        </p>
      )}
    </div>
  );
}

/** Discuss on an object: opens its latest side chat, or starts one about it. */
export function Discuss({ pid, anchor, alt, className }: { pid: string; anchor: SideChatAnchor; alt?: string; className?: string }) {
  const chats = useSideChats(pid);
  const about = chatsAbout(Object.fromEntries(chats.map((c) => [c.id, c])), pid, anchor, alt);
  const [busy, setBusy] = useState(false);
  const click = async () => {
    if (about[0]) return openChat(pid, about[0].id);
    setBusy(true);
    try { await startChat(pid, anchor); } catch { /* the button stays; nothing started */ } finally { setBusy(false); }
  };
  return <DiscussButton count={about.length} disabled={busy} onClick={() => void click()} className={className} />;
}
