// The one place that knows where the left list stops being a column and becomes a drawer:
// below 960px the page gets the whole width and the list opens over it; from 960px on the
// layout is the wide one. CSS uses the same number (max-width: 959px).
import { useSyncExternalStore } from "react";

export const LEFT_LIST_BREAKPOINT = 960;

export const narrowQuery = () => `(max-width: ${LEFT_LIST_BREAKPOINT - 1}px)`;

export function isNarrowLayout(): boolean {
  return typeof window !== "undefined" && !!window.matchMedia?.(narrowQuery()).matches;
}

/** Whether the window is below the left-list breakpoint, live on resize. */
export function useNarrowLayout(): boolean {
  return useSyncExternalStore(
    (onChange) => {
      const mq = window.matchMedia(narrowQuery());
      mq.addEventListener("change", onChange);
      return () => mq.removeEventListener("change", onChange);
    },
    () => isNarrowLayout(),
    () => false,
  );
}
