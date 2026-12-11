// The connection switcher (client connections design, step 4): every connection this
// app has used or can reach, grouped by where it runs, in one menu on the status bar.
// Picking one moves this window there; New window opens another window on the same
// connection, which can then switch on its own (one connection per window).
import { useEffect, useMemo, useState } from "react";
import { type Connection, canOpenWindows, currentConnection, listConnections, onConnectionsChanged, openInNewWindow, switchTo } from "../connections";
import { start } from "../store";
import { Fit, Icon, Menu, type MenuAction, type MenuGroup } from "../ui";

function stateNote(c: Connection): string | undefined {
  if (c.state?.signed_in === false) return "signed out";
  if (c.state?.asleep) return "asleep";
  return undefined;
}

function hostOf(url: string): string {
  try { return new URL(url).host; } catch { return url; }
}

/** The menu's groups: this computer's daemons, then one group per Quark Cloud, then actions. */
export function switcherGroups(list: Connection[], currentId: string, actions: {
  pick: (c: Connection) => void;
  newWindow?: () => void;
  addAddress: () => void;
  openCloud?: () => void;
}): MenuGroup[] {
  const entry = (c: Connection): MenuAction => ({
    label: c.name,
    icon: c.id === currentId ? <Icon name="check" size={13} /> : undefined,
    detail: c.id === currentId ? "this window" : stateNote(c),
    muted: c.state?.signed_in === false,
    onSelect: () => { if (c.id !== currentId) actions.pick(c); },
    testid: `connection-${c.id}`,
  });
  const groups: MenuGroup[] = [];
  const here = list.filter((c) => c.kind === "local");
  if (here.length) groups.push({ label: "This computer and other daemons", actions: here.map(entry) });
  const clouds = new Map<string, Connection[]>();
  for (const c of list) {
    if (c.kind !== "cloud" || !c.control) continue;
    clouds.set(c.control, [...(clouds.get(c.control) ?? []), c]);
  }
  for (const [control, cs] of clouds) {
    groups.push({ label: `Quark Cloud · ${hostOf(control)}`, actions: [...cs].sort((a, b) => a.name.localeCompare(b.name)).map(entry) });
  }
  const more: MenuAction[] = [];
  if (actions.newWindow) more.push({ label: "New window", icon: <Icon name="window" size={13} />, onSelect: actions.newWindow, testid: "connection-new-window" });
  more.push({ label: "Another daemon address…", icon: <Icon name="computer" size={13} />, onSelect: actions.addAddress, testid: "connection-add-address" });
  if (actions.openCloud) more.push({ label: "Quark Cloud…", icon: <Icon name="cloud" size={13} />, onSelect: actions.openCloud, testid: "connection-open-cloud" });
  groups.push({ actions: more });
  return groups;
}

export function ConnectionSwitcher({ onAddAddress, onOpenCloud }: { onAddAddress: () => void; onOpenCloud?: () => void }) {
  const [list, setList] = useState(listConnections);
  useEffect(() => onConnectionsChanged(() => setList(listConnections())), []);
  const current = currentConnection();
  const [error, setError] = useState<string | null>(null);
  const groups = useMemo(() => switcherGroups(list, current.id, {
    pick: (c) => { setError(null); switchTo(c); void start(); },
    newWindow: canOpenWindows() ? () => { openInNewWindow(current).catch((e) => setError(String(e?.message ?? e))); } : undefined,
    addAddress: onAddAddress,
    openCloud: onOpenCloud,
  }), [list, current.id, onAddAddress, onOpenCloud]);

  return (
    <>
      <Menu label="Connections" groups={groups} trigger={
        <button className="link mono sb-item sb-name" data-testid="connection-switcher"
          title={`${current.name} · ${current.address}`} aria-label={`Connection: ${current.name}`}>
          <Icon name={current.kind === "cloud" ? "cloud" : "computer"} size={13} />
          <Fit>{current.kind === "cloud" ? current.name : current.address}</Fit>
          <Icon name="chevron-down" size={11} />
        </button>
      } />
      {error && <Fit className="bad">{error}</Fit>}
    </>
  );
}
