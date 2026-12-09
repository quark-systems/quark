// Settings, one row each: what it does, one line of help, its control on the right, and anything wider
// (a list, a picker) under it. Rows sit in a SettingGroup, a heading with the question the group
// answers and a box around its rows. Text matching a search is marked with Highlight.
import React, { useEffect, useRef } from "react";
import { Icon, IconName } from "./Icon";
import { cx } from "./cx";

/** `text` with the first match of `query` marked, case ignored. */
export function Highlight({ text, query }: { text: string; query?: string }) {
  const q = query?.trim().toLowerCase();
  const i = q ? text.toLowerCase().indexOf(q) : -1;
  if (!q || i < 0) return <>{text}</>;
  return (
    <>
      {text.slice(0, i)}
      <mark className="rounded-[2px] bg-yellow/25 text-fg shadow-[inset_0_-1px_0_var(--yellow)]">{text.slice(i, i + q.length)}</mark>
      {text.slice(i + q.length)}
    </>
  );
}

export function SettingGroup({ id, title, question, icon, children, testid }: {
  id?: string; title: React.ReactNode; question?: React.ReactNode; icon?: IconName; children: React.ReactNode; testid?: string;
}) {
  return (
    <section id={id} className="flex flex-col gap-2.5" data-testid={testid} aria-label={typeof title === "string" ? title : undefined}>
      <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
        {icon && <span className="self-center text-dim"><Icon name={icon} /></span>}
        <h2 className="m-0 font-sans text-[17px] font-semibold text-fg">{title}</h2>
        {question && <span className="font-sans text-s text-dim">{question}</span>}
      </div>
      <div className="rounded-m border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line">{children}</div>
    </section>
  );
}

export function SettingRow({ id, title, help, query, control, children, tags, focused, testid }: {
  /** The anchor a link to this setting scrolls to. */
  id?: string;
  title: string; help?: React.ReactNode;
  /** The search text, to mark in the title. */
  query?: string;
  /** The control, right-aligned beside the title. */
  control?: React.ReactNode;
  /** Wider content under the title: a list, a picker, a form. */
  children?: React.ReactNode;
  /** Small status bits under the help line: a Badge, "Changed from default", a problem. */
  tags?: React.ReactNode;
  /** Scrolled to and outlined, e.g. after picking it from search. */
  focused?: boolean;
  testid?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => { if (focused) ref.current?.scrollIntoView({ block: "center", behavior: "smooth" }); }, [focused]);
  return (
    <div ref={ref} id={id} data-testid={testid} data-focused={focused || undefined}
      className={cx("flex scroll-mt-4 flex-col gap-3 px-4 py-3 transition-colors", focused && "bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent)]")}>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="flex min-w-0 flex-[1_1_280px] flex-col gap-1">
          <span className="font-sans text-control font-semibold text-fg"><Highlight text={title} query={query} /></span>
          {help && <span className="font-sans text-s text-dim">{help}</span>}
          {tags && <span className="flex flex-wrap items-center gap-2.5 pt-0.5">{tags}</span>}
        </div>
        {control && <div className="flex max-w-full shrink-0 flex-wrap items-center justify-end gap-2">{control}</div>}
      </div>
      {children && <div className="flex min-w-0 flex-col gap-3">{children}</div>}
    </div>
  );
}
