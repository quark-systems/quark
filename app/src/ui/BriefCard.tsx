// How a side chat hands off to the main coordinator: a short brief, never the transcript. `draft`
// is the editable form in the side chat (Ask, Because, Still open, Sources; how it is sent goes with
// the Send button in `actions`); `pending` is the card while the side chat writes the draft;
// without either it is the sent brief, read-only, with where it came from and its state.
import React from "react";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { StatePill, type PillState } from "./StatePill";

export type BriefIntentValue = "do" | "context" | "remember" | "decide";
/** How a brief goes to the coordinator; one brief, one way. The content is the same for each. */
export const BRIEF_INTENTS: { value: BriefIntentValue; label: string }[] = [
  { value: "do", label: "Do this" }, { value: "context", label: "For context" },
  { value: "remember", label: "Remember" }, { value: "decide", label: "Needs a decision" },
];
const WORD = Object.fromEntries(BRIEF_INTENTS.map((i) => [i.value, i.label])) as Record<BriefIntentValue, string>;

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="grid grid-cols-[84px_minmax(0,1fr)] items-start gap-2">
      <span className="pt-[7px] text-s text-dim">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

function Sources({ sources }: { sources: { title: string }[] }) {
  return (
    <span className="flex flex-wrap gap-1.5">
      {sources.map((s, i) => (
        <span key={i} className="inline-flex h-[22px] max-w-[240px] items-center gap-1.5 rounded-s border border-line-2 bg-surface-1 pr-2 pl-1 text-s text-fg">
          <span className="ui-cite" aria-hidden="true">{i + 1}</span><span className="truncate">{s.title}</span>
        </span>
      ))}
    </span>
  );
}

export function BriefCard(p: {
  draft?: boolean; intent: BriefIntentValue;
  /** The side chat is writing the draft: the card shows that, with `note` saying what it does. */
  pending?: boolean;
  /** Draft: the editable fields. Sent: the text. */
  ask: React.ReactNode; because?: React.ReactNode | string[]; open?: React.ReactNode;
  sources?: { title: string }[]; heading?: string; note?: React.ReactNode; footnote?: React.ReactNode;
  from?: React.ReactNode; state?: { state: PillState; label?: string }; actions?: React.ReactNode;
  children?: React.ReactNode; className?: string; testid?: string;
}) {
  const sources = p.sources ?? [];
  const because = Array.isArray(p.because)
    ? (p.because.length ? <ul className="m-0 flex flex-col gap-0.5 pl-[18px]">{p.because.map((b, i) => <li key={i}>{b}</li>)}</ul> : null)
    : p.because;
  const box = "flex flex-col gap-2 rounded-m border border-violet/40 bg-violet/10 px-3 py-2.5 text-m text-fg";
  if (p.pending) {
    return (
      <section className={cx(box, p.className)} aria-label={p.heading ?? "Brief for the coordinator"} aria-busy="true" data-testid={p.testid ?? "brief-pending"}>
        <div className="flex flex-wrap items-center gap-2">
          <strong>{p.heading ?? "Brief for the coordinator"}</strong>
          <span className="ml-auto"><StatePill state="busy" label="Drafting" /></span>
        </div>
        <span className="text-s text-dim">{p.note ?? "Writing the brief from this chat. You edit it before it goes."}</span>
        <span className="ui-skeleton h-3 w-4/5" aria-hidden="true" />
        <span className="ui-skeleton h-3 w-3/5" aria-hidden="true" />
      </section>
    );
  }
  if (p.draft) {
    return (
      <section className={cx(box, p.className)} aria-label="Brief for the coordinator" data-testid={p.testid ?? "brief-draft"}>
        <div className="flex flex-wrap items-baseline gap-2">
          <strong>{p.heading ?? "Brief for the coordinator"}</strong>
          <span className="text-s text-dim">{p.note ?? "Drafted from this chat. Edit before sending."}</span>
        </div>
        <Field label="Ask">{p.ask}</Field>
        {because && <Field label="Because">{because}</Field>}
        {p.open && <Field label="Still open">{p.open}</Field>}
        {p.children}
        {sources.length > 0 && <Field label="Sources"><Sources sources={sources} /></Field>}
        <div className="flex flex-wrap items-center gap-2">
          {p.footnote && <span className="text-s text-dim">{p.footnote}</span>}
          <span className="ml-auto flex flex-wrap gap-1.5">{p.actions}</span>
        </div>
      </section>
    );
  }
  return (
    <section className={cx(box, p.className)} aria-label="Brief from a side chat" data-testid={p.testid ?? "brief"}>
      <div className="flex min-w-0 items-center gap-2 text-s text-dim">
        <Icon name="side-chat" size={14} className="flex-none text-violet" />
        <span className="truncate">{p.from ?? "Side chat"}</span>
        <span className="ml-auto inline-flex h-5 items-center whitespace-nowrap rounded-full border border-line-2 px-2 text-fg">{WORD[p.intent]}</span>
        {p.state && <StatePill state={p.state.state} label={p.state.label} />}
      </div>
      <p className="m-0 font-semibold">{p.ask}</p>
      {because}
      {p.open && <p className="m-0 text-s text-dim">Still open: {p.open}</p>}
      {sources.length > 0 && <Sources sources={sources} />}
      {p.children}
      {p.actions && <div className="flex flex-wrap gap-1.5">{p.actions}</div>}
    </section>
  );
}
