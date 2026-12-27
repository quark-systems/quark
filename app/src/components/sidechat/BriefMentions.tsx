// `@` in the coordinator's message box: a list of side chats, workers and issues at the caret, and
// the briefs attached so far, above the text. Picking a side chat attaches its latest brief, never
// its transcript; one it has to draft is shown for the person to check first.
import { useEffect, useLayoutEffect, useMemo, useState, type KeyboardEvent, type RefObject } from "react";
import type { SideChat, SideChatBrief } from "../../api";
import { useBeadNames } from "../../beadNames";
import type { useBriefs } from "../../briefAttachments";
import { briefNote, matchesChat, mentionAt } from "../../sideChat";
import { useStore } from "../../store";
import { ago, isActive } from "../../util";
import { useLabels } from "../../persona";
import { BriefCard, Button, Fit, Icon, IconButton, StatePill, TextArea, TextInput, cx, type IconName } from "../../ui";
import { href } from "../../nav";
import { useSideChats } from "./ChatsPanel";

type Briefs = ReturnType<typeof useBriefs>;
interface Pick_ { key: string; icon: IconName; title: string; note: string; insert: string; chat?: SideChat }

const CHATS = 5, OTHERS = 5;
export const MENTIONS_ID = "composer-mentions";

/** The `@` list for the box in `box`: what it offers now, and the keys that work it. */
export function useMentions({ pid, text, setText, box, briefs }: {
  pid: string; text: string; setText: (t: string) => void; box: RefObject<HTMLElement | null>; briefs: Briefs;
}) {
  const [caret, setCaret] = useState(0);
  const [active, setActive] = useState(0);
  /** Where the `@` closed with Escape is, so it stays closed while that word is typed. */
  const [closed, setClosed] = useState<number | null>(null);
  const chats = useSideChats(pid);
  const tasks = useStore((s) => s.tasks);
  const issues = useBeadNames(pid);
  const l = useLabels(pid);
  const area = () => box.current?.querySelector<HTMLTextAreaElement>(".composer > textarea") ?? null;

  useLayoutEffect(() => { const a = area(); if (a && document.activeElement === a) setCaret(a.selectionStart); }, [text]);
  const at = mentionAt(text, caret);
  const start = at?.start ?? null, query = at?.query ?? "";
  useEffect(() => { setActive(0); }, [start, query]);
  useEffect(() => { if (start === null) setClosed(null); }, [start]);

  const picks = useMemo<Pick_[]>(() => {
    if (start === null) return [];
    const q = query.trim().toLowerCase();
    const attached = new Set(briefs.items.map((b) => b.chatId));
    const about = chats
      // One with no answer has nothing to brief; without `answers_since_brief` this quarkd can't attach briefs.
      .filter((c) => !c.archived && !!c.last_line && c.answers_since_brief !== undefined && !attached.has(c.id) && matchesChat(c, q))
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at)).slice(0, CHATS)
      .map((c): Pick_ => ({ key: c.id, icon: "side-chat", title: c.title, note: briefNote(c, ago), insert: `"${c.title}"`, chat: c }));
    const workers = Object.values(tasks)
      .filter((t) => t.project_id === pid && isActive(t.state) && t.title.toLowerCase().includes(q))
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
      .map((t): Pick_ => ({ key: t.id, icon: "worker", title: t.title, note: l.Role("worker"), insert: `"${t.title}"` }));
    const open = Object.values(issues)
      .filter((i) => i.status !== "closed" && i.issue_type !== "decision" && `${i.id} ${i.title}`.toLowerCase().includes(q))
      .map((i): Pick_ => ({ key: i.id, icon: "list", title: i.title, note: "Issue", insert: `${i.id} ("${i.title}")` }));
    return [...about, ...[...workers, ...open].slice(0, OTHERS)];
  }, [start, query, chats, tasks, issues, briefs.items, pid, l]);

  const shown = start !== null && closed !== start && picks.length > 0;
  const pick = (p: Pick_) => {
    if (start === null) return;
    const head = text.slice(0, start) + p.insert + " ";
    setText(head + text.slice(caret).replace(/^ /, ""));
    if (p.chat) briefs.attach(p.chat);
    requestAnimationFrame(() => { const a = area(); a?.focus(); a?.setSelectionRange(head.length, head.length); });
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (!shown || e.nativeEvent.isComposing) return;
    const n = picks.length;
    if (e.key === "ArrowDown") setActive((i) => (i + 1) % n);
    else if (e.key === "ArrowUp") setActive((i) => (i + n - 1) % n);
    else if ((e.key === "Enter" && !e.shiftKey && !e.metaKey && !e.ctrlKey) || e.key === "Tab") pick(picks[Math.min(active, n - 1)]);
    else if (e.key === "Escape") setClosed(start);
    else return;
    e.preventDefault();
  };
  return {
    shown, picks, pick, active: Math.min(active, picks.length - 1),
    /** For the box's textarea. */
    input: {
      onKeyDown,
      onSelect: (e: { currentTarget: HTMLTextAreaElement }) => setCaret(e.currentTarget.selectionStart),
      "aria-controls": shown ? MENTIONS_ID : undefined,
      "aria-activedescendant": shown ? `${MENTIONS_ID}-${Math.min(active, picks.length - 1)}` : undefined,
    },
  };
}

export function MentionMenu({ m }: { m: ReturnType<typeof useMentions> }) {
  if (!m.shown) return null;
  return (
    <div className="slash-menu mention-menu" role="listbox" id={MENTIONS_ID} aria-label="Side chats, workers and issues" data-testid="mention-menu">
      {m.picks.map((p, i) => {
        const group = p.chat ? "Side chats" : "Workers and issues";
        const first = i === 0 || !!m.picks[i - 1].chat !== !!p.chat;
        return (
          <div key={p.key} role="presentation">
            {first && <div className="px-2 pt-1.5 pb-0.5 text-s text-dim" role="presentation">{group}</div>}
            {/* Mouse down, not click: the box keeps its focus and caret. */}
            <button type="button" tabIndex={-1} role="option" id={`${MENTIONS_ID}-${i}`} aria-selected={i === m.active}
              className={cx("mention-item", i === m.active && "on")} onMouseDown={(e) => { e.preventDefault(); m.pick(p); }}>
              <Icon name={p.icon} size={14} className={p.chat ? "text-violet" : "text-dim"} />
              <Fit className="mention-title">{p.title}</Fit><Fit className="mention-note">{p.note}</Fit>
            </button>
          </div>
        );
      })}
    </div>
  );
}

const lines = (s: string) => s.split("\n");

/** The briefs the message carries, above its text. */
export function BriefTray({ pid, briefs }: { pid: string; briefs: Briefs }) {
  if (!briefs.items.length) return null;
  return (
    <div className="flex max-h-[40vh] flex-col gap-2 overflow-y-auto" data-testid="attached-briefs">
      {briefs.items.map((b) => {
        const remove = <Button kind="quiet" onClick={() => briefs.remove(b.chatId)} data-testid="attached-brief-remove">Remove</Button>;
        if (b.state === "drafting") {
          return <BriefCard key={b.chatId} pending intent="context" ask="" heading={`Brief from "${b.title}"`} note="Writing it from the side chat. You check it before you send." testid="attached-brief" />;
        }
        if (b.state === "ready" && b.brief?.state === "draft") {
          const d = b.brief;
          const edit = (p: Partial<SideChatBrief>) => briefs.edit(b.chatId, { ...d, ...p });
          return (
            <BriefCard key={b.chatId} draft intent="context" heading={`${d.update ? "Update" : "Brief"} from "${b.title}"`}
              note={d.update ? "Only what changed since the last brief. Check it before you send." : "Drafted from the side chat. Check it before you send."}
              ask={<TextInput value={d.ask} onChange={(e) => edit({ ask: e.target.value })} aria-label="Ask" data-testid="attached-brief-ask" />}
              because={<TextArea value={d.because.join("\n")} onChange={(e) => edit({ because: lines(e.target.value) })} aria-label="Because, one fact per line" rows={2} />}
              open={d.still_open.length ? <TextArea value={d.still_open.join("\n")} onChange={(e) => edit({ still_open: lines(e.target.value) })} aria-label="Still open, one per line" rows={1} /> : undefined}
              actions={remove} testid="attached-brief" />
          );
        }
        return (
          <div key={b.chatId} className="flex min-w-0 items-center gap-2 rounded-m border border-violet/40 bg-violet/10 py-1 pr-1 pl-2.5 text-m text-fg" data-testid="attached-brief">
            <Icon name="side-chat" size={14} className="flex-none text-violet" />
            <a className="min-w-0 truncate text-fg" href={href({ name: "sidechat", project: pid, chat: b.chatId })} title={b.brief?.ask ?? b.title}>{b.title}</a>
            <span className="ml-auto flex-none">{b.state === "failed"
              ? <StatePill state="failed" label="No brief" />
              : <span className="text-s text-dim">Brief sent {ago(b.brief?.sent_at)}</span>}</span>
            {b.state === "failed" && <Button kind="quiet" title={b.error} onClick={() => briefs.attach({ id: b.chatId, title: b.title })}>Try again</Button>}
            <IconButton label={`Remove the brief from ${b.title}`} onClick={() => briefs.remove(b.chatId)}><Icon name="close" size={14} /></IconButton>
          </div>
        );
      })}
      {briefs.items.map((b) => b.state === "failed" && b.error
        ? <p key={b.chatId} className="m-0 text-s text-danger-fg" role="alert">{b.title}: {b.error}</p> : null)}
    </div>
  );
}
