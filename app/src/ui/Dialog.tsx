// The one dialog: a question in the middle of the window that has to be answered before anything
// else. It replaces window.confirm and window.prompt everywhere. Three uses: confirm (a question
// and two named buttons), typed confirm (the name must be typed before deleting an org or a
// runtime), and form (a few fields). Radix Dialog traps focus and returns it to the trigger.
import React, { useEffect, useId, useRef, useState } from "react";
import { Dialog as RDialog } from "radix-ui";
import { errText } from "../util";
import { Banner } from "./Banner";
import { Button } from "./button";
import { cx } from "./cx";
import { TextInput } from "./form";
import { Icon } from "./Icon";
import { typedMatches } from "./text";
import { useLostEscape } from "./useLostEscape";

export function Dialog({ open, onOpenChange, title, children, consequences, keep, action, running, danger, form, typeToConfirm, canAct = true, onAction, testid, noCapture, person }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The question, naming the thing: "Remove Leo Marsh from Acme Robotics?". Never "Are you sure?". */
  title: string;
  /** One sentence on what happens, or the fields of a form. */
  children?: React.ReactNode;
  /** What follows from the action, one line each, with real counts. */
  consequences?: React.ReactNode[];
  /** The button that leaves things as they are, in words: "Keep Leo". Forms say "Cancel". Left out only when there is nothing to keep (a result to read, closed with Done). */
  keep?: string;
  /** The button that acts; it repeats the verb and the name: "Remove Leo". */
  action: string;
  /** The action button's words while it runs: "Removing…". */
  running?: string;
  /** The action removes or deletes something. */
  danger?: boolean;
  /** The body is fields: the dialog is wider and opens on the first field. */
  form?: boolean;
  /** A name that must be typed exactly before the action button works (deleting an org or a runtime). */
  typeToConfirm?: string;
  /** False while a form is not ready to send. */
  canAct?: boolean;
  /** Does it. The dialog closes when this resolves, and stays open with the reason when it throws. Resolving to false keeps it open (the caller shows a next step in it). */
  onAction: () => void | boolean | Promise<void | boolean>;
  testid?: string;
  /** Keep this subtree out of usage analytics (ph-no-capture). Portals render outside the page, so each needs its own mark. */
  noCapture?: boolean;
  /** The title or body names a person, so clicks send no element text. */
  person?: boolean;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [typed, setTyped] = useState("");
  const bodyId = useId();
  const keepRef = useRef<HTMLButtonElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  // What had focus when the dialog opened (the button that opened it), so focus goes back there:
  // Radix only does that for its own Trigger, and this dialog is opened by state.
  const opener = useRef<HTMLElement | null>(null);
  const wasOpen = useRef(false);
  if (open && !wasOpen.current && typeof document !== "undefined") opener.current = document.activeElement as HTMLElement | null;
  wasOpen.current = open;

  // Each opening starts clean: no half-typed name or old failure from last time.
  useEffect(() => { if (open) { setBusy(false); setError(null); setTyped(""); } }, [open]);

  const ready = canAct && (typeToConfirm === undefined || typedMatches(typed, typeToConfirm));
  const close = (next: boolean) => { if (!busy) onOpenChange(next); };
  const contentRef = useRef<HTMLDivElement>(null);
  // An Escape in the instant a list of choices or another dialog inside
  // this one closes reaches no Radix layer; take it when nobody else did.
  useLostEscape(open, () => close(false), contentRef, { enabled: !busy });

  const act = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!ready || busy) return;
    setBusy(true); setError(null);
    try {
      const stay = (await onAction()) === false;
      setBusy(false);
      if (!stay) onOpenChange(false);
    } catch (err) {
      setError(errText(err)); setBusy(false);
    }
  };

  return (
    <RDialog.Root open={open} onOpenChange={close}>
      <RDialog.Portal>
        <RDialog.Overlay className="fixed inset-0 z-50 grid place-items-center overflow-y-auto bg-[var(--scrim)] p-4">
          <RDialog.Content ref={contentRef} data-testid={testid} aria-describedby={bodyId}
            onEscapeKeyDown={(e) => { if (busy) e.preventDefault(); }}
            onInteractOutside={(e) => { if (busy) e.preventDefault(); }}
            onCloseAutoFocus={(e) => { e.preventDefault(); opener.current?.focus?.(); }}
            onOpenAutoFocus={(e) => {
              // A confirmation opens on the safe button; a form or a typed confirmation on its first field.
              e.preventDefault();
              const field = form || typeToConfirm !== undefined
                ? bodyRef.current?.querySelector<HTMLElement>("input:not([disabled]), textarea:not([disabled]), [role=combobox]:not([disabled]), [role=radio][aria-checked=true]")
                : null;
              (field ?? keepRef.current)?.focus();
            }}
            className={cx("box-border flex max-w-full flex-col rounded-l border border-line-2 bg-popover font-sans text-control text-fg outline-none",
              form ? "w-[560px]" : "w-[480px]", noCapture && "ph-no-capture")}>
            <form onSubmit={act} className="m-0 flex min-w-0 flex-col" {...(person ? { "data-person-text": "1" } : undefined)}>
              <div className="flex items-start gap-3 px-5 pt-5">
                <RDialog.Title className="m-0 min-w-0 flex-1 font-sans text-[15px] leading-[1.4] font-semibold wrap-anywhere">{title}</RDialog.Title>
                <RDialog.Close asChild>
                  <button type="button" aria-label="Close" disabled={busy}
                    className="-mt-1 -mr-1.5 grid size-7 flex-none cursor-pointer place-items-center rounded-s border-0 bg-transparent p-0 text-dim hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent disabled:cursor-default disabled:opacity-45">
                    <Icon name="close" size={14} />
                  </button>
                </RDialog.Close>
              </div>
              <div id={bodyId} ref={bodyRef} className="flex min-w-0 flex-col gap-3.5 px-5 pt-2.5 pb-1 text-dim">
                {children}
                {consequences && consequences.length > 0 && (
                  <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
                    {consequences.map((c, i) => (
                      <li key={i} className="flex items-baseline gap-2">
                        <span aria-hidden="true" className="size-[5px] flex-none -translate-y-0.5 rounded-full bg-faint" />
                        <span className="min-w-0 wrap-anywhere">{c}</span>
                      </li>
                    ))}
                  </ul>
                )}
                {typeToConfirm !== undefined && (
                  <label className="flex min-w-0 flex-col gap-2">
                    <span className="text-s text-dim">Type <b className="font-semibold text-fg wrap-anywhere">{typeToConfirm}</b> to confirm</span>
                    <TextInput value={typed} disabled={busy} autoComplete="off" spellCheck={false}
                      data-testid={testid ? `${testid}-typed` : undefined} onChange={(e) => setTyped(e.target.value)} />
                  </label>
                )}
              </div>
              {error && <div className="px-5 pt-3"><Banner tone="danger" title={`${action} didn't work.`}>{error}</Banner></div>}
              <div className="flex items-center justify-end gap-2 px-5 pt-4 pb-5">
                {keep && <Button ref={keepRef} kind="secondary" disabled={busy} onClick={() => close(false)}
                  data-testid={testid ? `${testid}-keep` : undefined}>{keep}</Button>}
                <Button type="submit" kind={danger ? "danger" : "primary"} disabled={!ready || busy} aria-busy={busy || undefined}
                  data-testid={testid ? `${testid}-action` : undefined}>
                  {busy && <Spinner />}{busy ? running ?? action : action}
                </Button>
              </div>
            </form>
          </RDialog.Content>
        </RDialog.Overlay>
      </RDialog.Portal>
    </RDialog.Root>
  );
}

/** A small turning ring for a button or field that is working. Still under reduced motion. */
export function Spinner({ label }: { label?: string }) {
  return <span role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true}
    className="inline-block size-3.5 flex-none animate-spin rounded-full border-2 border-line-2 border-t-accent motion-reduce:animate-none" />;
}
