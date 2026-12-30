// The left list as a drawer on narrow windows: below the breakpoint the list takes no room
// in the layout and opens over the page from the left, by a button at the top left of the
// header on every screen. The list itself is rendered once, by LeftList; this file only
// holds whether the drawer is open and the button that opens it.
import React, { useSyncExternalStore } from "react";
import { onNewSignin } from "../store";
import { Icon, IconButton, CountBadge } from "../ui";
import { useInbox } from "../components/inbox/AgentInbox";
import { useNarrowLayout } from "./breakpoint";

let open = false;
const listeners = new Set<() => void>();
onNewSignin(() => setOpen(false));

function setOpen(next: boolean) {
  if (open === next) return;
  open = next;
  listeners.forEach((l) => l());
}

export function useLeftListDrawer(): boolean {
  return useSyncExternalStore(
    (l) => { listeners.add(l); return () => listeners.delete(l); },
    () => open,
  );
}

export function openLeftListDrawer() { setOpen(true); }
export function closeLeftListDrawer() { setOpen(false); }
export function toggleLeftListDrawer() { setOpen(!open); }

/** The opener at the top left of the header. Shown only below the breakpoint; the CSS
 *  hides it on wide windows too, so a resize never flashes it. A quiet mark on it carries
 *  what the list would have shown: how many inbox items need you today. */
export function LeftListOpener() {
  const narrow = useNarrowLayout();
  const isOpen = useLeftListDrawer();
  const waiting = useInbox().filter((i) => i.lane === "needs").length;
  if (!narrow) return null;
  return (
    <span className="nav-drawer-opener-wrap">
      <IconButton
        className={"nav-drawer-opener" + (isOpen ? " on" : "")}
        label={isOpen ? "Close projects list" : "Open projects list"}
        aria-expanded={isOpen}
        aria-controls="left-list"
        onClick={toggleLeftListDrawer}
        data-testid="left-list-opener"
      >
        <Icon name="list" size={16} />
      </IconButton>
      {waiting > 0 && (
        <span className="nav-drawer-dot" data-testid="left-list-opener-attention"
          role="img" aria-label={`${waiting} need you`} title={`${waiting} need you`}>
          <CountBadge n={waiting} tone="needs-you" label={`${waiting} need you`} />
        </span>
      )}
    </span>
  );
}
