// The left list: which connection the window shows, All projects, then each project with its coordinator pinned on top and its
// workers under it, then Accounts and Hosts in the footer (plans/ui-shell-design.md). The app menu
// (Appearance, Updates, Setup) is the gear in its head.
import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Dialog as RDialog } from "radix-ui";
import { href, Route, useRoute } from "../nav";
import { api } from "../api";
import { setCollections, useCapabilities, useStore } from "../store";
import { ProductMark, CountBadge, Icon, Menu, MenuGroup, ProjectMark, Row, TextInput } from "../ui";
import { useLabels } from "../persona";
import { leftListGroups, ProjectGroup, topLevel, visibleProjects } from "./groups";
import { setTeamsFolded, useTeamsFolded } from "./teamsFolded";
import { useShowHidden } from "./reveal";
import { RemoveCollection } from "./RemoveCollection";
import { CollectionSection, collectionSections, dropped, moved, movedAmong } from "./collections";
import { useGroupByCollection } from "./grouping";
import { NextAttention } from "./NextAttention";
import { useInbox } from "../components/inbox/AgentInbox";
import "./shell.css";
import { BeadText } from "../ui/BeadText";
import { ConnectionSwitcher } from "./ConnectionSwitcher";
import { useDown } from "./connectionStatus";
import { canSwitch } from "../connections";
import { AppMenu } from "./AppMenu";
import { cloudControl, consoleUrl } from "../cloud";
import { openExternal } from "../links";
import { useNarrowLayout } from "./breakpoint";
import { closeLeftListDrawer, useLeftListDrawer } from "./LeftListDrawer";

export function LeftList({ mod }: { mod: string }) {
  const route = useRoute();
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);
  const decisions = useStore((s) => s.decisions);
  const showHidden = useShowHidden();
  const groups = useMemo(() => leftListGroups(visibleProjects(projects, showHidden), tasks, decisions), [projects, tasks, decisions, showHidden]);
  const openPrs = useStore((s) => Object.values(s.pullRequests).filter((p) => p.state === "open" || p.state === "draft").length);
  const collections = useStore((s) => s.collections);
  const caps = useCapabilities();
  // Nothing answered yet, or this connection is down: having no projects to list is not having none.
  const loaded = useStore((s) => !!s.health);
  const waiting = useInbox().filter((i) => i.lane === "needs").length;
  const down = useDown();
  const byCollection = useGroupByCollection();
  const grouped = byCollection && collections.length > 0;
  const sections = useMemo(() => collectionSections(collections, groups), [collections, groups]);
  /** Moves a collection among the others and saves each one's new place. */
  const moveCollection = async (id: string, delta: number) => {
    const was = collections.map((c) => c.id);
    const order = moved(was, id, delta);
    if (order.join("\u0000") === was.join("\u0000")) return;
    try {
      for (const [at, cid] of order.entries()) await api.updateCollection(cid, { position: at });
      setCollections(await api.collections());
    } catch { /* the order stays as it was */ }
  };

  // Below the breakpoint the same nav opens as a drawer over the page. Radix unmounts it
  // while closed, so what a person left in it is kept here, in the part that stays
  // mounted: the scroll of the project list and the fold of the Ungrouped section
  // (teams' folds live in the browser, collections' with the daemon). This part is
  // keyed by the sign-in, so the Ungrouped fold starts anew with a new sign-in.
  const narrow = useNarrowLayout();
  const drawerOpen = useLeftListDrawer();
  // Radix lets only the topmost layer listen for Escape, and the drawer puts
  // its listener back in an effect after a menu inside it closes, so an Escape
  // in that instant reaches no layer and is lost. This listener, last in the
  // bubble phase, takes only what nobody handled: a layer that took the press
  // has called preventDefault, a menu stops the event before it gets here.
  // It therefore also covers focus on the body, outside the drawer.
  useEffect(() => {
    if (!drawerOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
      if ((e.target as HTMLElement).closest?.("[data-rename-field]") || document.activeElement?.closest?.("[data-rename-field]")) return;
      // A press inside another dialog (opened over the drawer) belongs to it
      // alone, even before its layer has armed and called preventDefault.
      if ((e.target as HTMLElement).closest?.('[role="dialog"]') && !(e.target as HTMLElement).closest?.('[data-testid="left-list-drawer"]')) return;
      closeLeftListDrawer();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [drawerOpen]);
  const [ungroupedFolded, setUngroupedFolded] = useState(false);
  const savedScroll = useRef(0);
  const restoredFor = useRef<HTMLDivElement | null>(null);
  const scrollEl = useRef<HTMLDivElement | null>(null);
  const mountSeq = useRef(0);
  const restoredSeq = useRef(0);
  const opener = useRef<HTMLElement | null>(null);
  const wasDrawerOpen = useRef(false);
  if (drawerOpen && !wasDrawerOpen.current && typeof document !== "undefined") {
    opener.current = document.activeElement as HTMLElement | null;
  }
  wasDrawerOpen.current = drawerOpen;
  // Growing past the breakpoint shows the normal list again; a new place closes the drawer.
  useEffect(() => { if (!narrow && drawerOpen) closeLeftListDrawer(); }, [narrow, drawerOpen]);
  useEffect(() => { if (narrow) closeLeftListDrawer(); }, [route, narrow]);
  // Crossing the breakpoint moves the list out of the portal, which resets its
  // scrollTop without a ref call. Restore after the commit, before the async
  // scroll event for the reset can overwrite what was saved.
  useEffect(() => {
    if (scrollEl.current && scrollEl.current.scrollTop !== savedScroll.current) {
      scrollEl.current.scrollTop = savedScroll.current;
    }
    restoredSeq.current = mountSeq.current;
  }, [narrow, drawerOpen]);
  // Restore once, when the list element mounts (the drawer unmounts it while closed).
  // A stable callback, so React does not call it at every render and throw the person
  // back to the saved place. Detaching reads scrollTop at once: the scroll event for
  // the last move may not have fired yet, and closing fires a 0 of its own.
  const setScrollRef = useCallback((el: HTMLDivElement | null) => {
    if (!el) {
      // The node is already detached here, so its scrollTop has reset to 0: what
      // onScroll saved while it was connected is the place to keep.
      restoredFor.current = null;
      scrollEl.current = null;
      return;
    }
    scrollEl.current = el;
    mountSeq.current++;
    if (restoredFor.current !== el) {
      restoredFor.current = el;
      el.scrollTop = savedScroll.current;
    }
  }, []);

  const nav = (
    <nav id="left-list" className="left-list sidebar" aria-label="Projects"
      onClick={(e) => { if ((e.target as HTMLElement).closest("a[href]")) closeLeftListDrawer(); }}>
      <div className="drag-strip" data-tauri-drag-region />
      <div className="ll-head">
        <ProductMark size={20} className="ll-logo" />
        <a className="ll-brand" href={href({ name: "projects" })}>Quark</a>
        <AppMenu />
        <a className="ll-new" href={href({ name: "new" })} aria-label="New project" title="New project" data-testid="nav-new-project">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round"><path d="M12 5v14M5 12h14" /></svg>
        </a>
      </div>
      {canSwitch() && <ConnectionSwitcher mod={mod} />}
      {!down && <NextAttention mod={mod} />}
      <div className="ll-top">
        <Row href={href({ name: "projects" })} current={route.name === "projects" || route.name === "prs" || route.name === "decisionlog"} title="All projects"
          trail={openPrs ? <span className="ll-trail" data-testid="ll-open-prs">{openPrs} PR{openPrs === 1 ? "" : "s"}</span> : undefined}
          lead={<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><rect x="3" y="3" width="7" height="7" rx="1.5" /><rect x="14" y="3" width="7" height="7" rx="1.5" /><rect x="3" y="14" width="7" height="7" rx="1.5" /><rect x="14" y="14" width="7" height="7" rx="1.5" /></svg>} />
        <Row href={href({ name: "inbox" })} current={route.name === "inbox" && !route.id} title="Inbox" testid="ll-inbox"
          trail={<CountBadge n={waiting} tone="needs-you" label={`${waiting} need you`} />} lead={<Icon name="inbox" />} />
        <Row href={href({ name: "libraries" })} current={route.name === "libraries"} title="Library" testid="nav-libraries"
          lead={<Icon name="library" />} />
      </div>
      <div className="ll-projects" ref={setScrollRef} onScroll={(e) => {
        // Mounting fires a scroll with scrollTop 0 before this mount's restore
        // effect runs; a 0 before then is the reset, not a scroll back to the top.
        if (!e.currentTarget.isConnected) return;
        if (e.currentTarget.scrollTop === 0 && mountSeq.current !== restoredSeq.current) return;
        savedScroll.current = e.currentTarget.scrollTop;
      }}>
        {grouped
          ? sections.map((s) => (
              <CollectionRows key={s.id ?? "ungrouped"} section={s} route={route}
                ungroupedFolded={s.id === null ? ungroupedFolded : undefined}
                onUngroupedFold={s.id === null ? setUngroupedFolded : undefined}
                reorder={{ move: moveCollection, count: collections.length }} />
            ))
          : topLevel(groups).map((g) => <ProjectSection key={g.project.id} g={g} route={route} />)}
        {!groups.length && loaded && <div className="ll-empty">No projects yet. <a href={href({ name: "new" })}>Create one</a>.</div>}
      </div>
      <div className="ll-foot">
        <Row href={href({ name: "accounts" })} current={route.name === "accounts"} testid="nav-accounts" title={cloudControl() ? "Your agents" : "Accounts"}
          lead={<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><circle cx="12" cy="8" r="4" /><path d="M4 21c1.5-4 4.5-6 8-6s6.5 2 8 6" /></svg>} />
        {cloudControl() && (
          // The admin console is Quark Cloud's own web app, across all of an org's Clusters.
          <Row testid="nav-console" title="Console" lead={<Icon name="shield-check" />}
            onClick={() => void openExternal(consoleUrl(cloudControl()!))} />
        )}
        {caps.hosts && (
          <Row href={href({ name: "hosts" })} current={route.name === "hosts"} testid="nav-hosts" title="Hosts"
            lead={<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><rect x="3" y="4" width="18" height="7" rx="2" /><rect x="3" y="13" width="18" height="7" rx="2" /></svg>} />
        )}
      </div>
    </nav>
  );

  if (!narrow) return nav;
  // Radix holds focus inside the drawer and keeps the page behind out of reach, and
  // closes on Escape and the scrim; choosing a place closes it through the nav's click
  // handler above. A menu opened inside is its own topmost layer, so Escape closes the
  // menu first, then the drawer.
  return (
    <RDialog.Root open={drawerOpen} onOpenChange={(o) => {
      if (!o) {
        // Closing fires a scroll with scrollTop 0 before the list unmounts; keep
        // the place it was at when the close began.
        if (scrollEl.current) savedScroll.current = scrollEl.current.scrollTop;
        closeLeftListDrawer();
      }
    }}>
      <RDialog.Portal>
        <RDialog.Overlay className="left-list-scrim" data-testid="left-list-scrim" />
        <RDialog.Content className="left-list-drawer" data-testid="left-list-drawer"
          onEscapeKeyDown={(e) => { if ((e.target as HTMLElement).closest?.("[data-rename-field]")) e.preventDefault(); }}
          onOpenAutoFocus={(e) => {
            e.preventDefault();
            (e.currentTarget as HTMLElement).querySelector<HTMLElement>("a[href], button:not([disabled])")?.focus();
          }}
          onCloseAutoFocus={(e) => { e.preventDefault(); opener.current?.focus?.(); }}>
          <RDialog.Title className="sr-only">Projects</RDialog.Title>
          {nav}
        </RDialog.Content>
      </RDialog.Portal>
    </RDialog.Root>
  );
}

/** A project's row, and for a program office its teams under it. `under` is set on those teams' rows. */
function ProjectSection({ g, route, under }: { g: ProjectGroup; route: Route; under?: boolean }) {
  const l = useLabels(g.project.id);
  const coordCurrent = route.name === "project" && route.id === g.project.id;
  const folded = useTeamsFolded(g.project.id);
  const office = g.teams.length > 0;
  // Folded, the office's count stands for its teams' too, so nothing that waits on you is out of sight.
  const waiting = g.waiting + (folded ? g.teams.reduce((n, t) => n + t.waiting, 0) : 0);
  const role = office ? "Program office" : g.office && !under ? `Team of ${g.office}` : null;
  const sub = office && folded ? `Program office · ${g.teams.length} team${g.teams.length === 1 ? "" : "s"}`
    : role ? (g.coordSub === "Nothing waiting" ? role : `${role} · ${g.coordSub}`)
    : g.coordSub;
  return (
    <section className="ll-project" aria-label={g.project.name} data-testid="ll-project">
      {/* The project row is the coordinator's: there is one coordinator per project and its
          row went to the same place, so naming it on a row of its own cost a row per project.
          What it has to say stays, as the line under the project's name. */}
      <div className="ll-project-row">
      <Row href={href({ name: "project", id: g.project.id })} current={coordCurrent} testid="ll-coordinator"
        lead={<ProjectMark project={g.project.id} />}
        title={<span title={`${g.project.name} — ${l.Role("coordinator")}`}>{g.project.name}</span>}
        sub={sub}
        trail={<CountBadge n={waiting} tone="needs-you" label={`${waiting} waiting on you`} />} />
      {office && (
        <button type="button" className="ll-teams-toggle" aria-expanded={!folded} aria-label={`${g.project.name}'s teams`}
          title={folded ? `Show ${g.teams.length} team${g.teams.length === 1 ? "" : "s"}` : "Hide teams"}
          onClick={() => setTeamsFolded(g.project.id, !folded)} data-testid="ll-teams-toggle">
          <svg className={"ll-chevron" + (folded ? " folded" : "")} width="10" height="10" viewBox="0 0 24 24"
            fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M6 9l6 6 6-6" /></svg>
        </button>
      )}
      </div>
      {office && !folded && (
        <div className="ll-teams" role="group" aria-label={`Teams of ${g.project.name}`} data-testid="ll-teams">
          {g.teams.map((t) => <ProjectSection key={t.project.id} g={t} route={route} under />)}
        </div>
      )}
    </section>
  );
}

/** One collection's heading with its projects under it. Inside a collection the projects can be
 *  reordered by dragging, or with Alt and the arrow keys for anyone not using a mouse; the order
 *  is saved on the collection. Ungrouped projects have no order of their own, so they are not
 *  draggable. */
/** How a collection is moved among the others, from its heading's menu. */
interface CollectionReorder {
  move: (id: string, delta: number) => Promise<void>;
  /** How many collections there are: with one there is nothing to reorder. */
  count: number;
}

function CollectionRows({ section, route, reorder, ungroupedFolded, onUngroupedFold }: {
  section: CollectionSection; route: Route; reorder: CollectionReorder;
  /** Ungrouped only: its fold, held by LeftList so it survives the drawer closing. */
  ungroupedFolded?: boolean; onUngroupedFold?: (next: boolean) => void;
}) {
  const [dragging, setDragging] = useState<string | null>(null);
  const [over, setOver] = useState<string | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [draft, setDraft] = useState(section.name);

  const collapsed = section.id ? section.collapsed : !!ungroupedFolded;
  const sortable = section.id !== null && section.groups.length > 1;

  const reload = async () => setCollections(await api.collections());
  const rename = async (next: string) => {
    const name = next.trim();
    if (!section.id || name === "" || name === section.name) return;
    try { await api.updateCollection(section.id, { name }); await reload(); } catch { /* name kept */ }
  };
  const fold = async (next: boolean) => {
    if (!section.id) { onUngroupedFold?.(next); return; }
    try { await api.updateCollection(section.id, { collapsed: next }); await reload(); } catch { /* stays open */ }
  };

  const save = async (next: string[]) => {
    if (!section.id || next.join("\u0000") === section.members.join("\u0000")) return;
    try {
      await api.updateCollection(section.id, { projects: next });
      setCollections(await api.collections());
    } catch { /* the daemon refused it; the list stays as it was */ }
  };
  const drop = (before: string | null) => {
    const id = dragging;
    setDragging(null); setOver(null);
    // The whole membership is reordered, so a member the list is not showing keeps its place.
    if (id && id !== before) void save(dropped(section.members, id, before));
  };

  return (
    <section className="ll-collection" data-testid="ll-collection" aria-label={section.name}
      onDragOver={(e) => { if (sortable && dragging) { e.preventDefault(); setOver(null); } }}
      onDrop={(e) => { if (sortable && dragging) { e.preventDefault(); drop(null); } }}>
      <div className="ll-collection-head">
        {renaming ? (
          <TextInput autoFocus value={draft} aria-label={`Rename ${section.name}`} data-testid="ll-collection-rename" data-rename-field="1"
            onChange={(e) => setDraft(e.target.value)}
            onBlur={() => setRenaming(false)}
            onKeyDown={(e) => {
              if (e.key === "Escape") setRenaming(false);
              if (e.key === "Enter") { setRenaming(false); void rename(draft); }
            }} />
        ) : (<>
          <h2 className="ll-collection-name">
            <button type="button" className="ll-collection-toggle" aria-expanded={!collapsed}
              onClick={() => void fold(!collapsed)} data-testid="ll-collection-toggle">
              <svg className={"ll-chevron" + (collapsed ? " folded" : "")} width="10" height="10" viewBox="0 0 24 24"
                fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M6 9l6 6 6-6" />
              </svg>
              {section.name}
              {section.groups.length > 0 && (
                <span className="ll-collection-count">({section.groups.length})</span>
              )}
            </button>
          </h2>
          <span className="ll-collection-rule" aria-hidden="true" />
          {section.id && (
            <Menu label={`${section.name} collection`} align="end" trigger={
              <button type="button" className="ll-collection-menu" aria-label={`${section.name} collection`} data-testid="ll-collection-menu">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><circle cx="5" cy="12" r="1.6" /><circle cx="12" cy="12" r="1.6" /><circle cx="19" cy="12" r="1.6" /></svg>
              </button>
            } groups={menuGroups(section.id, section.name, reorder, () => { setDraft(section.name); setRenaming(true); }, () => setRemoving(true))} />
          )}
        </>)}
      </div>
      {removing && section.id && <RemoveCollection id={section.id} name={section.name} onClose={() => setRemoving(false)} />}
      {!collapsed && section.groups.length === 0 && <p className="ll-collection-empty">Nothing in here yet.</p>}
      {!collapsed && section.groups.map((g) => (
        <div key={g.project.id} className={"ll-collection-item" + (over === g.project.id ? " ll-drop-before" : "")}
          draggable={sortable}
          onDragStart={(e) => { setDragging(g.project.id); e.dataTransfer.effectAllowed = "move"; e.dataTransfer.setData("text/plain", g.project.id); }}
          onDragEnd={() => { setDragging(null); setOver(null); }}
          onDragOver={(e) => { if (sortable && dragging) { e.preventDefault(); e.stopPropagation(); setOver(g.project.id); } }}
          onDrop={(e) => { if (sortable && dragging) { e.preventDefault(); e.stopPropagation(); drop(g.project.id); } }}
          onKeyDown={(e) => {
            if (!sortable || !e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
            e.preventDefault();
            void save(movedAmong(section.members, section.groups.map((x) => x.project.id), g.project.id, e.key === "ArrowUp" ? -1 : 1));
          }}>
          <ProjectSection g={g} route={route} />
        </div>
      ))}
    </section>
  );
}

/** A collection heading's menu: rename it, move it among the others, or remove it. The Reorder
 *  group is left out while it is the only collection. */
function menuGroups(id: string, name: string, reorder: CollectionReorder, rename: () => void, remove: () => void): MenuGroup[] {
  const groups: MenuGroup[] = [{ actions: [{ label: "Rename", onSelect: rename }] }];
  if (reorder.count > 1) {
    groups.push({ label: "Reorder", actions: [
      { label: "Move up", testid: "ll-collection-up", onSelect: () => void reorder.move(id, -1) },
      { label: "Move down", testid: "ll-collection-down", onSelect: () => void reorder.move(id, 1) },
    ] });
  }
  groups.push({ actions: [{ label: "Remove collection", onSelect: remove }] });
  return groups;
}
