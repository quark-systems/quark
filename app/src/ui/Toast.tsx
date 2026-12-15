// A short "that worked" at the bottom left after an action that saves at once: a switch, a role
// change, a rename, a copy. One at a time, five seconds, paused while pointed at or focused, with
// an optional Undo. Success only: a failure belongs in a Banner or beside the field.
import React, { createContext, useCallback, useContext, useRef, useState } from "react";
import { Toast as RToast } from "radix-ui";
import { buttonClass } from "./button";
import { cx } from "./cx";
import { StateShape } from "./StatePill";

export interface ToastOptions {
  /** Puts the change back. Shown as an Undo button. */
  undo?: () => void;
}
type Show = (message: string, options?: ToastOptions) => void;

const ToastContext = createContext<Show>(() => {});

/** Says `message` in a toast: `const toast = useToast(); toast("Org name saved")`. */
export function useToast(): Show {
  return useContext(ToastContext);
}

/** Wraps the part of the app that may toast. `viewportClassName` places the corner (default: 24px in from the window's bottom left). */
export function ToastProvider({ children, viewportClassName }: { children: React.ReactNode; viewportClassName?: string }) {
  const [toast, setToast] = useState<{ id: number; message: string; undo?: () => void } | null>(null);
  const next = useRef(0);
  const show = useCallback<Show>((message, options) => {
    setToast({ id: ++next.current, message, undo: options?.undo });
  }, []);
  return (
    <RToast.Provider duration={5000} swipeDirection="left" label="Notification">
      <ToastContext.Provider value={show}>{children}</ToastContext.Provider>
      {toast && (
        <RToast.Root key={toast.id} type="background" data-testid="ui-toast"
          onOpenChange={(open) => { if (!open) setToast((cur) => (cur?.id === toast.id ? null : cur)); }}
          className="box-border inline-flex min-h-10 max-w-[420px] items-center gap-2.5 rounded-m border border-line-2 bg-popover py-1.5 pr-2 pl-3.5 font-sans text-control text-fg shadow-popover">
          <StateShape state="done" />
          <RToast.Description className="min-w-0 flex-1 py-1 wrap-anywhere">{toast.message}</RToast.Description>
          {toast.undo && (
            <RToast.Action altText={`Undo: ${toast.message}`} asChild>
              <button type="button" className={buttonClass("quiet", "h-7 px-2")} onClick={toast.undo} data-testid="ui-toast-undo">Undo</button>
            </RToast.Action>
          )}
        </RToast.Root>
      )}
      <RToast.Viewport className={cx("fixed z-[60] m-0 flex list-none flex-col p-0 outline-none", viewportClassName ?? "bottom-6 left-6")} />
    </RToast.Provider>
  );
}
