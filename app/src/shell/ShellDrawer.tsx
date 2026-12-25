// Collapsible bottom terminal drawer (Q5): VSCodium-style tabs of the current
// Project's shells. Shells run in quark-ptyd; their output streams over
// /v1/shells/{id}/stream and never enters the event log.
import React, { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { api, NotAvailable, Terminal } from "../api";
import { useRoute } from "../nav";
import { isPaused, useStore, taskOf } from "../store";
import { mountTerminal, resetTerm, TermHandle, TermStatus } from "../terminal";
import { Button, Icon, IconButton } from "../ui";
import { errText } from "../util";

let drawerOpen = false;
const drawerListeners = new Set<() => void>();

function setDrawerOpen(next: boolean) {
  if (drawerOpen === next) return;
  drawerOpen = next;
  drawerListeners.forEach((l) => l());
}

export function useShellDrawer(): boolean {
  return useSyncExternalStore(
    (l) => { drawerListeners.add(l); return () => drawerListeners.delete(l); },
    () => drawerOpen,
  );
}

export function openShellDrawer() { setDrawerOpen(true); }
export function closeShellDrawer() { setDrawerOpen(false); }
export function toggleShellDrawer() { setDrawerOpen(!drawerOpen); }

/** VS Code-style bottom-panel toggle icon pinned in the top-right of the main area. */
export function ShellToggle() {
  const open = useShellDrawer();
  return (
    <IconButton
      className={"shell-toggle" + (open ? " on" : "")}
      label={open ? "Hide terminal panel (Ctrl+`)" : "Show terminal panel (Ctrl+`)"}
      aria-pressed={open}
      onClick={toggleShellDrawer}
      data-testid="shell-toggle"
    >
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.3" aria-hidden="true">
        <rect x="1.75" y="2.25" width="12.5" height="11.5" rx="1.5" />
        <line x1="2" y1="9.75" x2="14" y2="9.75" />
        {open && <rect x="2.25" y="10.25" width="11.5" height="3" fill="currentColor" stroke="none" />}
      </svg>
    </IconButton>
  );
}

export function ShellDrawer() {
  const open = useShellDrawer();
  const route = useRoute();
  const projects = useStore((s) => s.projects);
  const taskProject = useStore((s) => (route.name === "task" ? taskOf(s, route.id)?.project_id ?? null : null));
  const instanceId = useStore((s) => s.instanceId);
  const paused = useStore((s) => s.asleep || s.authExpired);

  const [shells, setShells] = useState<Terminal[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [creating, setCreating] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [height, setHeight] = useState(260);
  const [retryGen, setRetryGen] = useState(0);

  const projectId = route.name === "project"
    ? route.id
    : "project" in route && typeof route.project === "string"
      ? route.project
      : taskProject;
  const projectName = projectId ? projects[projectId]?.name ?? null : null;
  const projectRef = useRef(projectId);
  projectRef.current = projectId;

  // Shells belong to a Project: switching Project or daemon shows that one's tabs.
  useEffect(() => {
    setShells([]);
    setActiveId(null);
    setErr(null);
    setUnavailable(false);
  }, [instanceId, projectId]);

  const createOne = useCallback(async () => {
    const project = projectRef.current;
    if (isPaused() || !project) return;
    setCreating(true);
    setErr(null);
    try {
      const term = await api.createShell(project);
      setShells((prev) => (prev.some((s) => s.id === term.id) ? prev : [...prev, term]));
      setActiveId(term.id);
    } catch (e) {
      if (e instanceof NotAvailable) setUnavailable(true);
      else setErr(errText(e));
    } finally {
      setCreating(false);
    }
  }, []);

  useEffect(() => {
    if (!open || paused || !projectId) return;
    let live = true;
    setLoading(true);
    setErr(null);
    api.shells(projectId)
      .then(async (list) => {
        if (!live) return;
        setUnavailable(false);
        if (list.length === 0) {
          const created = await api.createShell(projectId);
          if (!live) return;
          setShells([created]);
          setActiveId(created.id);
        } else {
          setShells(list);
          setActiveId((cur) => (cur && list.some((s) => s.id === cur) ? cur : list[0].id));
        }
      })
      .catch((e) => {
        if (!live) return;
        if (e instanceof NotAvailable) setUnavailable(true);
        else setErr(errText(e));
      })
      .finally(() => {
        if (live) setLoading(false);
      });
    return () => { live = false; };
  }, [open, paused, instanceId, projectId]);

  const closeTab = async (id: string) => {
    const idx = shells.findIndex((s) => s.id === id);
    const remaining = shells.filter((s) => s.id !== id);
    setShells(remaining);
    if (activeId === id) {
      const next = remaining[Math.min(idx, remaining.length - 1)]?.id ?? null;
      setActiveId(next);
    }
    resetTerm(id);
    if (remaining.length === 0) closeShellDrawer();
    try {
      await api.closeShell(id);
    } catch (e) {
      if (!(e instanceof NotAvailable)) setErr(errText(e));
    }
  };

  const startResize = (e: React.MouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = height;
    const onMove = (ev: MouseEvent) => {
      const maxH = typeof window !== "undefined" ? Math.max(200, Math.floor(window.innerHeight * 0.7)) : 560;
      setHeight(Math.max(140, Math.min(maxH, startH + (startY - ev.clientY))));
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  if (!open) return null;

  return (
    <section
      className="shell-panel"
      style={{ height }}
      aria-label="Terminal"
      data-testid="shell-drawer"
    >
      <div className="shell-resize" onMouseDown={startResize} role="separator" aria-orientation="horizontal" aria-label="Resize terminal panel" />
      <div className="shell-bar">
        <div className="shell-tabs" role="tablist" aria-label="Open terminals">
          {shells.map((s) => {
            const on = s.id === activeId;
            const label = s.title || "shell";
            return (
              <div key={s.id} className={"shell-tab" + (on ? " on" : "")} data-testid={`shell-tab-${s.id}`}>
                <button
                  type="button"
                  role="tab"
                  aria-selected={on}
                  className="shell-tab-btn"
                  onClick={() => setActiveId(s.id)}
                  title={label}
                >
                  <span className="shell-tab-icon mono" aria-hidden="true">&gt;_</span>
                  <span className="ellipsis">{label}</span>
                </button>
                <IconButton
                  className="shell-tab-close"
                  label={`Close ${label}`}
                  onClick={() => void closeTab(s.id)}
                  data-testid={`shell-close-${s.id}`}
                >
                  <Icon name="close" size={12} />
                </IconButton>
              </div>
            );
          })}
          <IconButton
            className="shell-add"
            label="New terminal"
            disabled={creating || unavailable || paused || !projectId}
            onClick={() => void createOne()}
            data-testid="shell-new"
          >
            <Icon name="plus" size={13} />
          </IconButton>
        </div>
        <div className="shell-actions">
          {loading && <span className="faint">opening…</span>}
          {err && <span className="bad ellipsis" title={err}>{err}</span>}
          <IconButton
            className="shell-hide"
            label="Hide terminal panel (Ctrl+`)"
            onClick={closeShellDrawer}
            data-testid="shell-hide"
          >
            <Icon name="close" size={13} />
          </IconButton>
        </div>
      </div>
      <div className="shell-body">
        {!projectId ? (
          <div className="shell-empty faint" data-testid="shell-no-project">
            <span>Open a Project to use its terminals.</span>
          </div>
        ) : unavailable ? (
          <div className="unavailable">
            <div className="u-title">Shell terminals are not available from this daemon yet</div>
          </div>
        ) : activeId ? (
          <ShellTerminalBody
            key={`${activeId}:${retryGen}`}
            id={activeId}
            onRetry={() => { resetTerm(activeId); setRetryGen((g) => g + 1); }}
          />
        ) : !loading && !err ? (
          <div className="shell-empty faint">
            <span>{projectName ? `No terminals open in ${projectName}.` : "No terminals open."}</span>
            <Button onClick={() => void createOne()}>New terminal</Button>
          </div>
        ) : null}
      </div>
    </section>
  );
}

function useTermStatus(h: TermHandle | null): TermStatus {
  const [, force] = useState(0);
  useEffect(() => {
    if (!h) return;
    const f = () => force((n) => n + 1);
    h.onStatus.add(f);
    return () => { h.onStatus.delete(f); };
  }, [h]);
  return h?.status ?? "connecting";
}

function ShellTerminalBody({ id, onRetry }: { id: string; onRetry: () => void }) {
  const container = useRef<HTMLDivElement>(null);
  const [handle, setHandle] = useState<TermHandle | null>(null);
  const status = useTermStatus(handle);

  useEffect(() => {
    const el = container.current;
    if (!el) return;
    const mounted = mountTerminal(id, el, { typing: true, source: "shell" });
    setHandle(mounted.handle);
    return () => mounted.unmount();
  }, [id]);

  if (status === "unavailable") {
    return <div className="unavailable"><div className="u-title">{handle?.error ?? "Terminal unavailable"}</div></div>;
  }
  if (status === "error") {
    return (
      <div className="shell-empty">
        <span className="bad">{handle?.error ?? "Terminal failed"}</span>
        <Button onClick={onRetry}>Retry</Button>
      </div>
    );
  }
  return <div className="shell-term" ref={container} data-testid={`shell-term-${id}`} />;
}
