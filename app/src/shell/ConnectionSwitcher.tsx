// The connection switcher, at the top of the left list: which Quark this window shows, and a menu
// to show another one here or in a new window. Everything else about connections is on the
// Connections screen.
import React, { useEffect } from "react";
import { canOpenWindows, checkConnection, type Connection, openInNewWindow, switchTo } from "../connections";
import { go, parseRoute } from "../nav";
import { onNewSignin, start } from "../store";
import { errText } from "../util";
import { Fit, Icon, Kbd, Menu, type IconName, type MenuGroup } from "../ui";
import { type ShownConnection, statusLine, useConnections } from "./connectionStatus";

export function connectionIcon(c: Connection): IconName {
  return c.kind === "cloud" ? "cloud" : c.id === "local" ? "computer" : "link";
}

/** Shows `c` in this window, from anywhere in the app. */
export function showConnection(c: Connection) {
  switchTo(c);
  // The Connections screen is no connection's own place, so a switch made on it goes to the projects.
  if (parseRoute(location.hash).name === "connections") go({ name: "projects" });
  void start();
}

/** Opens `c` in its own window; says why when it can't. */
export function openWindow(c: Connection) {
  openInNewWindow(c).catch((e) => console.warn("open window", errText(e)));
}

/** The menu: every connection with its status, then adding and managing them. */
export function switcherGroups(list: ShownConnection[], actions: {
  pick: (c: Connection) => void;
  newWindow?: (c: Connection) => void;
  add: () => void;
  manage: () => void;
}, mod?: string): MenuGroup[] {
  return [
    {
      label: "Show in this window",
      actions: list.map(({ c, status, current }, i) => ({
        label: c.name,
        person: true,
        icon: <Icon name={connectionIcon(c)} />,
        description: <Line c={c} status={status} />,
        current,
        detail: mod && i < 9 ? <Kbd keys={`${mod}${i + 1}`} /> : undefined,
        onSelect: () => { if (!current) actions.pick(c); },
        testid: `connection-${c.id}`,
        aside: actions.newWindow && {
          icon: <Icon name="window" size={15} />, label: `Open ${c.name} in a new window`,
          onSelect: () => actions.newWindow!(c), testid: `connection-window-${c.id}`,
        },
      })),
    },
    {
      actions: [
        { label: "Add connection…", icon: <Icon name="plus" />, onSelect: actions.add, testid: "connection-add" },
        { label: "Manage connections…", icon: <Icon name="settings" />, onSelect: actions.manage, testid: "connection-manage" },
      ],
    },
  ];
}

function Line({ c, status }: Pick<ShownConnection, "c" | "status">) {
  return (
    <span className="flex min-w-0 items-center gap-1.5 text-s text-dim">
      <span className={`ui-dot ${status.tone}`} aria-hidden="true" />
      <Fit>{statusLine(c, status)}</Fit>
    </span>
  );
}

/** How long a connection's last check stands before opening the menu asks again. */
const FRESH_MS = 30_000;
const checked = new Map<string, number>();
onNewSignin(() => checked.clear());

/** Asks the connections this window isn't showing how they are, so the menu doesn't say what was true yesterday. */
function refresh(list: ShownConnection[]) {
  for (const { c, current } of list) {
    if (current || Date.now() - (checked.get(c.id) ?? 0) < FRESH_MS) continue;
    checked.set(c.id, Date.now());
    void checkConnection(c);
  }
}

/** The digit shortcuts that switch connection. Kept outside the left list so they still
 *  reach it when the list is a closed drawer on a narrow window; the switcher itself is
 *  only the menu. A browser keeps these keys for its own tabs, so they are the desktop
 *  app's only. */
export function useConnectionShortcuts(mod: string) {
  const { list } = useConnections();
  const keys = canOpenWindows();
  useEffect(() => {
    if (!keys) return;
    const onKey = (e: KeyboardEvent) => {
      const held = mod === "⌘" ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (!held || e.shiftKey || e.altKey || !/^Digit[1-9]$/.test(e.code)) return;
      const to = list[Number(e.code.slice(5)) - 1];
      if (!to) return;
      // Capture phase, so it works while a terminal has focus.
      e.preventDefault(); e.stopPropagation();
      if (!to.current) showConnection(to.c);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [list, keys, mod]);
}

export function ConnectionSwitcher({ mod }: { mod: string }) {
  const { list, current } = useConnections();
  const { c, status } = current;
  const keys = canOpenWindows();

  return (
    <div className="px-2.5 pb-2">
      <Menu label="Connections" onOpen={() => refresh(list)} width={348}
        groups={switcherGroups(list, {
          pick: showConnection,
          newWindow: keys ? openWindow : undefined,
          add: () => go({ name: "connections", id: "add" }),
          manage: () => go({ name: "connections" }),
        }, keys ? mod : undefined)}
        trigger={
          <button type="button" data-testid="connection-switcher" data-person-text="1" aria-label={`Connection: ${c.name}, ${status.word}`}
            className="flex min-h-12 w-full cursor-pointer items-center gap-2.5 rounded-m border border-line-2 bg-surface-2 px-2.5 py-1.5 text-left font-sans text-control text-fg hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent data-[state=open]:bg-selection">
            <span className="text-dim"><Icon name={connectionIcon(c)} /></span>
            <span className="flex min-w-0 flex-1 flex-col gap-0.5">
              <Fit className="font-semibold">{c.name}</Fit>
              <span className="flex min-w-0 items-center gap-1.5 text-s text-dim">
                <span className={`ui-dot ${status.tone}`} aria-hidden="true" /><Fit>{status.word}</Fit>
              </span>
            </span>
            <span className="text-dim"><Icon name="up-down" size={14} /></span>
          </button>
        } />
    </div>
  );
}
