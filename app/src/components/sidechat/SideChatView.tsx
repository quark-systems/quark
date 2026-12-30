// One side chat, open as a project panel tab beside the coordinator: what it is about, the
// conversation (cited answers, suggestions the person presses), and its briefs to the coordinator
// with the trail of what the coordinator did about each. It reads and suggests only.
import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  api, ApiError, followSideChatAnswer, INTENT_WORD, type BriefIntent, type DecisionOption, type SideChat, type SideChatBrief, type SideChatDetail,
  type SideChatMessage, type SideChatSuggestion,
} from "../../api";
import { go, href } from "../../nav";
import { putSideChat, setIssueSeed, useStore } from "../../store";
import { useDraft } from "../../drafts";
import { ago } from "../../util";
import { useLabels } from "../../persona";
import {
  BeadMarkdown, BRIEF_INTENTS, BriefCard, Button, Select, CitedAnswer, StatePill, StepRow, SuggestionCard, TextArea, TextInput, Trail, type CiteSource,
} from "../../ui";
import { Composer } from "../Composer";
import { briefPill, briefTrail, chatPill, markChatRead } from "../../sideChat";
import { anchorHref, anchorLabel, sourceHref } from "./anchors";
import { WriteOn } from "./WriteOn";

function errText(e: unknown): string {
  return e instanceof ApiError || e instanceof Error ? e.message : String(e);
}

/** Where the chat's brief is: being drafted, waiting for the person's edits, or neither. */
const Briefing = createContext<{ drafting: boolean; draft: boolean }>({ drafting: false, draft: false });

/** Loads a side chat and keeps it current: its events, and the coordinator outbox its queued briefs wait in. */
function useSideChat(id: string) {
  const activity = useStore((s) => s.sideChatActivity[id] ?? 0);
  const chat = useStore((s) => s.sideChats[id]);
  const outbox = useStore((s) => (chat ? s.outbox[chat.project_id] : undefined));
  const [detail, setDetail] = useState<SideChatDetail | null>(null);
  const [missing, setMissing] = useState(false);
  const reload = useCallback(() => api.sideChat(id).then((d) => { setDetail(d); putSideChat(d.chat); }, (e) => {
    if (e instanceof ApiError && e.status === 404) setMissing(true);
  }), [id]);
  useEffect(() => { void reload(); }, [reload, activity, outbox]);
  return { detail, missing, reload };
}

/** The answer the side chat is writing now, while it answers; null before its first words. */
function useLiveAnswer(id: string, busy: boolean): string | null {
  const [text, setText] = useState<string | null>(null);
  useEffect(() => {
    setText(null);
    if (!busy) return;
    let stop = () => {};
    let retry = 0;
    let over = false;
    const follow = () => {
      stop = followSideChatAnswer(id, (t) => setText(t || null), () => {
        // The turn may not have started yet; look again while the chat says it is answering.
        if (!over) retry = window.setTimeout(follow, 400);
      });
    };
    follow();
    return () => { over = true; stop(); window.clearTimeout(retry); };
  }, [id, busy]);
  return busy ? text : null;
}

export function SideChatView({ pid, id }: { pid: string; id: string }) {
  const { detail, missing, reload } = useSideChat(id);
  const live = useLiveAnswer(id, detail?.chat.state === "busy");
  const l = useLabels(pid);
  const [text, setText] = useDraft(`side-chat:${id}`);
  const [err, setErr] = useState<string | null>(null);
  const [drafting, setDrafting] = useState(false);
  const end = useRef<HTMLDivElement>(null);
  const chat = detail?.chat;
  useEffect(() => { if (chat) markChatRead(chat); }, [chat]);
  const count = (detail?.messages.length ?? 0) + (detail?.briefs.length ?? 0);
  useEffect(() => { end.current?.scrollIntoView?.({ block: "end" }); }, [count, chat?.state, live, drafting]);

  if (missing) return <div className="empty">This side chat does not exist on the daemon.</div>;
  if (!detail || !chat) return <div className="empty">Loading…</div>;

  const busy = chat.state === "busy";
  const sent = detail.briefs.some((b) => b.sent_at && b.state !== "withdrawn");
  const draft = detail.briefs.find((b) => b.state === "draft");
  const asked = detail.messages.some((m) => m.role === "user");

  const ask = async (q: string) => {
    const t = q.trim();
    if (!t || busy) return;
    setErr(null);
    setText("");
    try { putSideChat(await api.askSideChat(id, t)); void reload(); } catch (e) { setErr(errText(e)); setText(t); }
  };
  const draftBrief = async (b?: { intent?: BriefIntent; ask?: string }) => {
    setErr(null);
    setDrafting(true);
    try { await api.draftBrief(id, b); await reload(); } catch (e) { setErr(errText(e)); } finally { setDrafting(false); }
  };
  const archive = async () => {
    try { putSideChat(await api.updateSideChat(id, { archived: !chat.archived })); } catch (e) { setErr(errText(e)); }
  };

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="side-chat-view">
      <Header chat={chat} pid={pid} onArchive={() => void archive()} />
      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 py-3" data-testid="side-chat-log">
        {!detail.messages.length && (
          <p className="m-0 text-m text-dim">
            A side chat with the {l.role("coordinator")} that stays out of its main conversation. It reads and suggests; to get
            something done, send the {l.role("coordinator")} a brief.
          </p>
        )}
        <Briefing.Provider value={{ drafting, draft: !!draft }}>
          <Timeline detail={detail} pid={pid} onFollowUp={(q) => void ask(q)} onDraft={(b) => void draftBrief(b)} onError={setErr} />
        </Briefing.Provider>
        {drafting && !draft && <BriefCard pending intent="do" ask="" heading={`Brief for the ${l.role("coordinator")}`} testid="brief-pending" />}
        {draft && <BriefDraft key={draft.id} pid={pid} chatId={id} brief={draft} onDone={() => void reload()} />}
        {busy && (live
          ? <CitedAnswer author="Side chat" when="writing…" testid="side-chat-live">
              <div className="cursor-blink-last" aria-live="polite" aria-busy="true"><BeadMarkdown text={live} project={pid} /></div>
            </CitedAnswer>
          : <div className="text-m" data-testid="side-chat-busy"><span className="shimmer">Thinking…</span></div>)}
        {chat.state === "failed" && chat.error && (
          <p className="m-0 text-m text-danger-fg" role="alert" data-testid="side-chat-error">The answer failed: {chat.error}</p>
        )}
        <div ref={end} />
      </div>
      {err && <p className="m-0 px-4 pb-1 text-s text-danger-fg" role="alert">{err}</p>}
      <div className="flex flex-col gap-2 border-0 border-t border-solid border-line px-3 py-2">
        <div className="flex items-center gap-2">
          <span className="text-s text-dim">
            {sent ? `Sent to the ${l.role("coordinator")}. Send an update when something changes.` : `Only you see this chat; the ${l.role("coordinator")} sees what you send it.`}
          </span>
          <span className="ml-auto" />
          {/* While a brief is being drafted or edited, its card holds the state and the Send button. */}
          {!drafting && !draft && <Button kind="secondary" disabled={!asked || busy} onClick={() => void draftBrief()} data-testid="send-to-coordinator"
            title={`Draft a brief for the ${l.role("coordinator")} from this chat; you edit it before it goes`}>
            {sent ? "Send update" : `Send to ${l.role("coordinator")}`}
          </Button>}
        </div>
        <Composer value={text} onChange={setText} onSend={() => void ask(text)} sending={busy}
          label="Message the side chat" placeholder={busy ? "Answering…" : "Ask about this on the side"} />
      </div>
    </div>
  );
}

function Header({ chat, pid, onArchive }: { chat: SideChat; pid: string; onArchive: () => void }) {
  const a = chat.anchor;
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(chat.title);
  const save = async () => {
    setEditing(false);
    const t = title.trim();
    if (t && t !== chat.title) putSideChat(await api.updateSideChat(chat.id, { title: t }));
  };
  const pill = chatPill(chat);
  return (
    <div className="flex flex-col gap-1.5 border-0 border-b border-solid border-line px-4 py-2.5">
      <div className="flex min-w-0 items-center gap-2">
        {editing
          ? <TextInput value={title} autoFocus onChange={(e) => setTitle(e.target.value)} onBlur={() => void save()} aria-label="Side chat title"
              onKeyDown={(e) => { if (e.key === "Enter") void save(); if (e.key === "Escape") { setTitle(chat.title); setEditing(false); } }} />
          : <button type="button" className="min-w-0 cursor-text truncate border-0 bg-transparent p-0 text-left text-m font-semibold text-fg" title="Rename"
              onClick={() => { setTitle(chat.title); setEditing(true); }} data-testid="side-chat-title"><WriteOn text={chat.title} /></button>}
        <span className="ml-auto" />
        {chat.state !== "idle" && <StatePill state={pill.state} label={pill.label} />}
        <Button kind="quiet" onClick={onArchive} data-testid="side-chat-archive">{chat.archived ? "Restore" : "Archive"}</Button>
      </div>
      <div className="flex min-w-0 items-center gap-2 text-s text-dim">
        {a ? <a href={anchorHref(pid, a)} className="truncate" data-testid="side-chat-anchor">About {anchorLabel(a)}</a> : <span>Standalone</span>}
        {chat.harness && <span className="ml-auto whitespace-nowrap">{chat.harness}{chat.model ? ` · ${chat.model}` : ""}</span>}
      </div>
    </div>
  );
}

type Row = { at: string; m?: SideChatMessage; b?: SideChatBrief };

/** Messages and sent briefs in time order; a brief's own steps show on its trail, not here. */
function Timeline({ detail, pid, onFollowUp, onDraft, onError }: {
  detail: SideChatDetail; pid: string; onFollowUp: (q: string) => void;
  onDraft: (b?: { intent?: BriefIntent; ask?: string }) => void; onError: (e: string | null) => void;
}) {
  const rows = useMemo(() => {
    const out: Row[] = [];
    for (const m of detail.messages) if (!m.brief_id) out.push({ at: m.created_at, m });
    for (const b of detail.briefs) if (b.sent_at || b.state === "withdrawn") out.push({ at: b.sent_at ?? b.created_at, b });
    return out.sort((x, y) => x.at.localeCompare(y.at));
  }, [detail]);
  const lastAnswer = [...detail.messages].reverse().find((m) => m.role === "assistant")?.id;
  return <>{rows.map((r) => r.b
    ? <SentBrief key={r.b.id} chat={detail.chat} brief={r.b} messages={detail.messages} />
    : <Message key={r.m!.id} m={r.m!} pid={pid} chat={detail.chat} latest={r.m!.id === lastAnswer}
        onFollowUp={onFollowUp} onDraft={onDraft} onError={onError} />)}</>;
}

function Message({ m, pid, chat, latest, onFollowUp, onDraft, onError }: {
  m: SideChatMessage; pid: string; chat: SideChat; latest: boolean; onFollowUp: (q: string) => void;
  onDraft: (b?: { intent?: BriefIntent; ask?: string }) => void; onError: (e: string | null) => void;
}) {
  const l = useLabels(pid);
  if (m.role === "user") {
    return <div className="ml-8 min-w-0 max-w-[85%] self-end rounded-m bg-surface-2 px-3 py-2 text-m text-fg whitespace-pre-wrap wrap-anywhere" data-testid="side-chat-user">{m.text}</div>;
  }
  if (m.role === "status") {
    return <ol className="m-0 list-none py-0 pr-0 pl-5"><StepRow state="done" title={m.text} when={ago(m.created_at)} /></ol>;
  }
  if (m.role === "coordinator") {
    return (
      <div className="rounded-m border border-line px-3 py-2 text-m text-fg" data-testid="side-chat-coordinator-question">
        <span className="text-s text-dim">The {l.role("coordinator")} asked</span>
        <p className="m-0">{m.text}</p>
      </div>
    );
  }
  const sources: CiteSource[] = m.sources.map((s) => ({ title: s.title, meta: s.meta, href: sourceHref(pid, s) }));
  return (
    <CitedAnswer author="Side chat" when={ago(m.created_at)} sources={sources} followUps={latest ? m.follow_ups : []} onFollowUp={onFollowUp}
      testid="side-chat-answer"
      after={m.suggestions.length ? <>{m.suggestions.map((s, i) => <Suggestion key={i} s={s} pid={pid} chat={chat} onDraft={onDraft} onError={onError} />)}</> : null}>
      <BeadMarkdown text={m.text} project={pid} cites={m.sources.length} />
    </CitedAnswer>
  );
}

/** One suggested action and the button that does it. */
function Suggestion({ s, pid, chat, onDraft, onError }: {
  s: SideChatSuggestion; pid: string; chat: SideChat; onDraft: (b?: { intent?: BriefIntent; ask?: string }) => void; onError: (e: string | null) => void;
}) {
  const l = useLabels(pid);
  const decision = useStore((st) => s.decision != null
    ? Object.values(st.decisions).find((d) => d.project_id === pid && d.number === s.decision) : undefined);
  const [done, setDone] = useState<string | null>(null);
  const [pressed, setPressed] = useState(false);
  const briefing = useContext(Briefing);
  const draftIt = (b?: { intent?: BriefIntent; ask?: string }) => { setPressed(true); onDraft(b); };
  const answer = async () => {
    if (!decision || !s.option) return;
    try {
      await api.answerDecision(decision.id, { answer: s.option, why: `Discussed in side chat "${chat.title}"`, via: "app" });
      setDone(`Answered D-${decision.number}`);
    } catch (e) { onError(errText(e)); }
  };
  const action = (() => {
    switch (s.action) {
      case "answer_decision":
        return decision && decision.state === "open" && s.option
          ? <Button kind="primary" onClick={() => void answer()} data-testid="suggestion-answer">Answer decision</Button>
          : null;
      case "file_issue":
        return <Button kind="secondary" data-testid="suggestion-file-issue"
          onClick={() => { setIssueSeed({ project_id: pid, text: [s.title, s.text].filter(Boolean).join("\n\n") }); go({ name: "issues", project: pid }); }}>File issue</Button>;
      case "remember":
        return <Button kind="secondary" onClick={() => draftIt({ intent: "remember", ask: s.text })} data-testid="suggestion-remember">Remember</Button>;
      case "send_to_coordinator":
        return <Button kind="primary" onClick={() => draftIt()} data-testid="suggestion-send">Send to {l.role("coordinator")}</Button>;
    }
  })();
  return (
    // Once pressed, the card says where its brief is instead of offering the button again.
    <SuggestionCard actions={done ? <StatePill state="done" label={done} />
      : pressed && briefing.drafting ? <StatePill state="busy" label="Drafting the brief…" testid="suggestion-state" />
      : pressed && briefing.draft ? <StatePill state="done" label="Brief ready below: edit and send" testid="suggestion-state" />
      : action}>{s.text}</SuggestionCard>
  );
}

/** A brief as sent, with the trail of what happened to it. */
function SentBrief({ chat, brief, messages }: { chat: SideChat; brief: SideChatBrief; messages: SideChatMessage[] }) {
  const pill = briefPill(brief);
  const steps = briefTrail(brief, messages).map((s) => ({ ...s, when: ago(s.when) }));
  const [busy, setBusy] = useState(false);
  const withdraw = async () => {
    setBusy(true);
    try { await api.withdrawBrief(chat.id, brief.id); } finally { setBusy(false); }
  };
  return (
    <BriefCard intent={brief.intent} ask={brief.ask} because={brief.because} open={brief.still_open.join("; ") || undefined}
      sources={brief.sources} from={brief.update ? "Update to the coordinator" : "Brief to the coordinator"} state={pill} testid="side-chat-brief"
      actions={brief.state === "queued" ? <Button kind="quiet" disabled={busy} onClick={() => void withdraw()} data-testid="brief-withdraw">Withdraw</Button> : undefined}>
      <Trail label="From the coordinator" steps={steps} testid="brief-trail" />
    </BriefCard>
  );
}

const lines = (s: string) => s.split("\n").map((x) => x.replace(/^\s*[-*]\s*/, "").trim()).filter(Boolean);

/** The brief the side chat drafted, editable, then sent with its intent. */
function BriefDraft({ pid, chatId, brief, onDone }: { pid: string; chatId: string; brief: SideChatBrief; onDone: () => void }) {
  const l = useLabels(pid);
  const who = l.role("coordinator");
  const [intent, setIntent] = useState<BriefIntent>(brief.intent);
  const [ask, setAsk] = useState(brief.ask);
  const [because, setBecause] = useState(brief.because.join("\n"));
  const [open, setOpen] = useState(brief.still_open.join("\n"));
  const [options, setOptions] = useState(brief.options.map((o) => o.label + (o.consequence ? ` — ${o.consequence}` : "")).join("\n"));
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const send = async () => {
    setErr(null);
    setBusy(true);
    const opts: DecisionOption[] = lines(options).map((o) => {
      const [label, ...rest] = o.split(/\s+—\s+|\s+-\s+/);
      return { label: label.trim(), consequence: rest.join(" — ").trim() || null };
    });
    try {
      await api.sendBrief(chatId, brief.id, { intent, ask: ask.trim(), because: lines(because), still_open: lines(open), options: intent === "decide" ? opts : [] });
      onDone();
    } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const discard = async () => {
    setBusy(true);
    try { await api.withdrawBrief(chatId, brief.id); onDone(); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  // One brief, sent one of four ways: the fields are the same; only where it lands differs.
  const where: Record<BriefIntent, string> = {
    do: `The ${who} acts on it at its next turn.`, context: `A note in the ${who}'s inbox; it starts no turn.`,
    remember: "Proposed for Project memory; you review it in Memory.", decide: "Opens a decision for you in Needs you.",
  };
  const sendWord: Record<BriefIntent, string> = { do: `Send to ${who}`, context: "Send as a note", remember: "Propose memory", decide: "Open decision" };
  return (
    <BriefCard draft intent={intent} heading={brief.update ? `Update for the ${who}` : `Brief for the ${who}`}
      note={brief.update ? "Only what changed since the last brief." : undefined}
      ask={<TextInput value={ask} onChange={(e) => setAsk(e.target.value)} aria-label="Ask" data-testid="brief-ask" />}
      because={<TextArea value={because} onChange={(e) => setBecause(e.target.value)} aria-label="Because, one fact per line" rows={3} data-testid="brief-because" />}
      open={<TextArea value={open} onChange={(e) => setOpen(e.target.value)} aria-label="Still open, one per line" rows={2} />}
      sources={brief.sources}
      footnote={err ? <span className="text-danger-fg" role="alert">{err}</span> : where[intent]}
      actions={<>
        <Button kind="quiet" disabled={busy} onClick={() => void discard()}>Discard</Button>
        <Select value={intent} onValueChange={(v) => setIntent(v as BriefIntent)} disabled={busy} aria-label="How to send it" testid="brief-intent" className="w-auto">
          {BRIEF_INTENTS.map((i) => <option key={i.value} value={i.value}>{i.label}</option>)}
        </Select>
        <Button kind="primary" disabled={busy || !ask.trim()} onClick={() => void send()} data-testid="brief-send">{busy ? "Sending…" : sendWord[intent]}</Button>
      </>}>
      {intent === "decide" && (
        <div className="grid grid-cols-[84px_minmax(0,1fr)] items-start gap-2">
          <span className="pt-[7px] text-s text-dim">Options</span>
          <TextArea value={options} onChange={(e) => setOptions(e.target.value)} rows={3} data-testid="brief-options"
            aria-label="Options, one per line, as label — consequence" placeholder={"Switch now — merges #95 today\nWait a week — shadow keeps comparing"} />
        </div>
      )}
    </BriefCard>
  );
}
