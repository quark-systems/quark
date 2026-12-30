import { useEffect, useRef, type RefObject } from "react";

// Radix lets only the topmost layer listen for Escape, and puts a layer's
// listener back in an effect after a list of choices or another dialog over
// it has closed, so an Escape pressed in that instant reaches no layer and
// is lost. This listener, last in the bubble phase on window, takes only
// what nobody handled: a layer that took the press has called
// preventDefault, and a list of choices stops the event before it gets
// here. It also covers focus on the body, outside the layer.
export function lostEscapeTakes(e: KeyboardEvent, el: HTMLElement | null): boolean {
  if (e.key !== "Escape" || e.defaultPrevented || e.isComposing || e.keyCode === 229) return false;
  const target = e.target as HTMLElement | null;
  if (target?.closest?.("[data-rename-field]") || document.activeElement?.closest?.("[data-rename-field]")) return false;
  if (!el || !el.isConnected) return false;
  // A plain dialog (one without Radix, so without data-state) that the press
  // lands in owns it: the press belongs to that dialog, not to this layer.
  // One that is just leaving, marked data-state="closed", does not swallow it.
  const dialog = target?.closest?.('[role="dialog"]');
  if (dialog && dialog !== el && dialog.isConnected && dialog.getAttribute("data-state") !== "closed" && !dialog.contains(el) && !el.contains(dialog)) return false;
  // A layer still on the page above this one owns the press: a list of
  // choices or another dialog or drawer that has not left yet. When Radix
  // has closed such a layer for this same key it has already called
  // preventDefault above, so a layer that has just become the topmost one
  // is not closed by the press that closed the one over it.
  for (const other of document.querySelectorAll('[data-state="open"]')) {
    if (other === el || el.contains(other) || other.contains(el)) continue;
    if (el.compareDocumentPosition(other) & Node.DOCUMENT_POSITION_FOLLOWING) return false;
  }
  return true;
}

export function useLostEscape(open: boolean, close: () => void, ref: RefObject<HTMLElement | null>, opts?: { enabled?: boolean }) {
  const closeRef = useRef(close);
  closeRef.current = close;
  const enabled = opts?.enabled ?? true;
  useEffect(() => {
    if (!open || !enabled) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (lostEscapeTakes(e, ref.current)) closeRef.current();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, enabled, ref]);
}
