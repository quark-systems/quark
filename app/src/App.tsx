import React, { useEffect, useRef, useState } from "react";
import { RouteView } from "./routes";
import { resumeWorkspace, useCapabilities, useStore } from "./store";
import { QuarkLoader, WAKING_LINES } from "./ui/QuarkLoader";
import { openRemotePanel, StatusBar } from "./shell/StatusBar";
import { LeftList } from "./shell/LeftList";
import { Dock, MOD } from "./shell/Dock";
import { ShellDrawer, ShellToggle, toggleShellDrawer } from "./shell/ShellDrawer";
import { goNextAttention, useAttention } from "./shell/NextAttention";
import { parseRoute, useRoute } from "./nav";
import { Palette } from "./Palette";
import { checkFirstRun } from "./firstRun";
import { chooseTelemetry, loadTelemetry, markAsked, shouldAsk, useTelemetry } from "./telemetry";
import { screen } from "./analytics";
import { onCluster } from "./cloud";
import { go } from "./nav";
import { api, connectionKind, remoteConnection } from "./api";
import { markInstallSeen, seenInstall, setUpdateStatus, updateBanner, useUpdateStatus } from "./appUpdate";
import { UpdateBannerView } from "./screens/Updates";
import { Banner, Button } from "./ui";
import { ScreenBoundary } from "./shell/ScreenBoundary";
import { HealthBanner } from "./shell/SystemHealth";


export function App() {
  const [palette, setPalette] = useState(false);
  const route = useRoute();
  const queue = useAttention();
  const dock = useRef<HTMLInputElement>(null);
  // The Agents tab (the project route, or a worker open in it) has the coordinator's own box; every other screen has the dock.
  const hasDock = route.name !== "project" && route.name !== "task" && route.name !== "sidechat";
  const health = useStore((s) => s.health);
  const caps = useCapabilities();
  useEffect(() => { if (health) { void checkFirstRun(); void loadTelemetry(); } }, [health]);
  useEffect(() => { screen(location.hash); }, [route.name]);
  const latest = useRef({ queue, shells: caps.shells !== false });
  latest.current = { queue, shells: caps.shells !== false };

  useEffect(() => {
    // Capture phase, so shortcuts work even when a terminal has focus.
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (!mod || e.shiftKey || e.altKey) return;
      const k = e.key.toLowerCase();
      if (k === "`" || e.code === "Backquote") {
        // Ctrl+` only: Cmd+` is the Mac's own "next window".
        if (!latest.current.shells || !e.ctrlKey || e.metaKey) return;
        e.preventDefault(); e.stopPropagation();
        toggleShellDrawer();
      } else if (k === "p") { e.preventDefault(); e.stopPropagation(); setPalette((p) => !p); }
      else if (k === "k") {
        e.preventDefault(); e.stopPropagation(); setPalette(false);
        const box = dock.current ?? document.querySelector<HTMLElement>('[data-testid="dock"] input, [data-testid="coordinator-chat"] textarea');
        box?.focus();
      } else if (k === "j") {
        e.preventDefault(); e.stopPropagation();
        // Read the route from the URL: a key pressed right after navigating can beat the re-render.
        goNextAttention(latest.current.queue, parseRoute(location.hash));
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  return (
    <div className="app">
      <LeftList mod={MOD} />
      <main className="main">
        <AuthExpiredBar />
        <WorkspaceAsleepBar />
        {health && <HealthBanner />}
        {health && caps.updates && <UpdateBar />}
        {health && <TelemetryAsk />}
        <div className="main-stage">
          {caps.shells !== false && <ShellToggle />}
          <ScreenBoundary resetKey={JSON.stringify(route)}><RouteView /></ScreenBoundary>
        </div>
        {hasDock && <Dock ref={dock} mod={MOD} />}
        {caps.shells !== false && <ShellDrawer />}
      </main>
      <StatusBar />
      {palette && <Palette onClose={() => setPalette(false)} />}
    </div>
  );
}

function AuthExpiredBar() {
  const authExpired = useStore((s) => s.authExpired);
  if (!authExpired) return null;
  // A 401 is about this connection's credential: a Quark Cluster signs in again through
  // Quark Cloud (no reload, which would not sign in); a hosted page through its gateway,
  // whose sign-in runs on page load.
  const cloud = connectionKind() === "cloud";
  const name = remoteConnection()?.name ?? "this Quark Cluster";
  return (
    <div className="session-banner auth-expired" role="alert" data-testid="auth-expired-banner">
      <span>{cloud ? `Signed out of Quark Cloud. Sign in to reach ${name}.` : "You were signed out. Sign in again to reconnect."}</span>
      <span className="spacer" />
      <Button
        kind="primary"
        data-testid="sign-in-again"
        onClick={() => { if (cloud) openRemotePanel(); else location.reload(); }}
      >
        {cloud ? "Sign in to Quark Cloud" : "Sign in again"}
      </Button>
    </div>
  );
}

function WorkspaceAsleepBar() {
  const asleep = useStore((s) => s.asleep);
  const authExpired = useStore((s) => s.authExpired);
  const [waking, setWaking] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  if (!asleep || authExpired) return null;
  const resume = async () => {
    setWaking(true);
    setErr(null);
    try {
      await resumeWorkspace();
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setWaking(false);
    }
  };
  return (
    <>
    {waking && <QuarkLoader overlay title="Waking Quark" lines={WAKING_LINES} note="Nothing is lost while Quark sleeps." />}
    <div className="session-banner workspace-asleep" role="status" data-testid="workspace-asleep-banner">
      <span>{waking ? "Waking Quark…" : "Quark is asleep"}</span>
      {err && <span className="bad ellipsis">{err}</span>}
      <span className="spacer" />
      <Button kind="primary" disabled={waking} onClick={() => void resume()} data-testid="resume-workspace">
        {waking ? "Resuming…" : "Resume"}
      </Button>
    </div>
    </>
  );
}

/** Quark updates, above every screen but Updates itself. */
function UpdateBar() {
  const route = useRoute();
  const status = useUpdateStatus();
  const [seen, setSeen] = useState(seenInstall());
  // Updates are this computer's (the app and QuarkBar), asked of its own daemon even while the app shows a cloud data plane.
  const banner = route.name === "updates" ? null : updateBanner(status, seen, !!remoteConnection());
  if (!banner) return null;
  const last = status?.last_install;
  const dismiss = banner.action === "open" && last ? () => { markInstallSeen(last.started_at); setSeen(last.started_at); } : undefined;
  return <UpdateBannerView banner={banner} onDismiss={dismiss}
    onInstall={() => { api.installUpdate().then(setUpdateStatus, () => { location.hash = "#/updates"; }); }} />;
}

/** Asks once whether to share usage, until the person answers here or on Privacy. */
function TelemetryAsk() {
  const s = useTelemetry();
  const route = useRoute();
  const [, redraw] = useState(0);
  if (route.name === "privacy" || !shouldAsk(s, undefined, onCluster())) return null;
  return (
    <div className="telemetry-ask" data-testid="telemetry-ask">
      <Banner tone="info" title="Help improve Quark?"
        action={<>
          <Button kind="primary" onClick={() => void chooseTelemetry("usage")} data-testid="telemetry-ask-share">Share usage</Button>
          <Button onClick={() => go({ name: "privacy" })}>Details</Button>
          <Button onClick={() => { markAsked(); redraw((n) => n + 1); }} data-testid="telemetry-ask-no">Not now</Button>
        </>}>
        Share which features you use and AI usage totals. Never prompts, code or names. You can change it in Privacy.
      </Banner>
    </div>
  );
}
