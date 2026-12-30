import React, { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { RouteView } from "./routes";
import { resumeWorkspace, useCapabilities, useStore } from "./store";
import { connectionId, onConnectionChange } from "./api/client";
import { QuarkLoader, WAKING_LINES } from "./ui/QuarkLoader";
import { StatusBar } from "./shell/StatusBar";
import { ConnectionDownBar, ConnectionDownPage } from "./shell/ConnectionDown";
import { APART, useDown } from "./shell/connectionStatus";
import { watchDeviceLinks } from "./shell/deviceCode";
import { LeftList } from "./shell/LeftList";
import { LeftListOpener } from "./shell/LeftListDrawer";
import { useConnectionShortcuts } from "./shell/ConnectionSwitcher";
import { Dock } from "./shell/Dock";
import { MOD } from "./shell/askContext";
import { closeQuickAsk, QuickAsk, toggleQuickAsk } from "./shell/QuickAsk";
import { ShellDrawer, ShellToggle, toggleShellDrawer } from "./shell/ShellDrawer";
import { goNextAttention, useAttention } from "./shell/NextAttention";
import { parseRoute, useRoute } from "./nav";
import { Palette } from "./Palette";
import { checkFirstRun } from "./firstRun";
import { chooseTelemetry, loadTelemetry, markAsked, shouldAsk, useTelemetry } from "./telemetry";
import { screen } from "./analytics";
import { onCluster } from "./cloud";
import { go } from "./nav";
import { api, isHostedPage, remoteConnection } from "./api";
import { markInstallSeen, seenInstall, setUpdateStatus, updateBanner, useUpdateStatus } from "./appUpdate";
import { UpdateBannerView } from "./screens/Updates";
import { Banner, Button } from "./ui";
import { ScreenBoundary } from "./shell/ScreenBoundary";
import { HealthBanner } from "./shell/SystemHealth";
import { UpdatedBar } from "./shell/UpdatedBar";

export function App() {
  const [palette, setPalette] = useState(false);
  const route = useRoute();
  const queue = useAttention();
  const dock = useRef<HTMLInputElement>(null);
  // The Agents tab (the project route, or a worker open in it) has the coordinator's own box; every other screen has the dock, which asks on the side.
  const hasDock = route.name !== "project" && route.name !== "task" && route.name !== "sidechat";
  const health = useStore((s) => s.health);
  const caps = useCapabilities();
  useConnectionShortcuts(MOD);
  // Nothing to show from this connection: its page says so, except on the screens that don't need it.
  const down = useDown();
  const downPage = down && !(down === "signed_out" && isHostedPage()) && (!APART.has(route.name) || (down === "needs_code" && isHostedPage())) ? down : null;
  useEffect(watchDeviceLinks, []);
  useEffect(() => { if (health) { void checkFirstRun(); void loadTelemetry(); } }, [health]);
  useEffect(() => { screen(location.hash); }, [route.name]);
  const latest = useRef({ queue, shells: caps.shells !== false });
  latest.current = { queue, shells: caps.shells !== false };
  // A new sign-in starts the shell afresh too: what the left list, dock, drawer,
  // status bar, quick ask and palette loaded for the last sign-in is not kept.
  // ConnectionDownBar is not keyed: it is in the middle of signing in.
  const conn = useSyncExternalStore(onConnectionChange, connectionId, () => "local");
  const signinKey = `${conn}#${useStore((s) => s.signinEpoch)}`;

  useEffect(() => {
    // Capture phase, so shortcuts work even when a terminal has focus.
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (!mod || e.altKey) return;
      const k = e.key.toLowerCase();
      if (e.shiftKey) {
        if (k !== "k") return;
        e.preventDefault(); e.stopPropagation(); setPalette(false);
        return toggleQuickAsk();
      }
      if (k === "`" || e.code === "Backquote") {
        // Ctrl+` only: Cmd+` is the Mac's own "next window".
        if (!latest.current.shells || !e.ctrlKey || e.metaKey) return;
        e.preventDefault(); e.stopPropagation();
        toggleShellDrawer();
      } else if (k === "p") { e.preventDefault(); e.stopPropagation(); closeQuickAsk(); setPalette((p) => !p); }
      else if (k === "k") {
        e.preventDefault(); e.stopPropagation(); setPalette(false); closeQuickAsk();
        const box = dock.current ?? document.querySelector<HTMLElement>('[data-testid="dock"] input, [data-testid="coordinator-chat"] textarea');
        box?.focus();
      } else if (k === "j") {
        e.preventDefault(); e.stopPropagation(); closeQuickAsk();
        // Read the route from the URL: a key pressed right after navigating can beat the re-render.
        goNextAttention(latest.current.queue, parseRoute(location.hash));
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  return (
    <div className="app">
      <React.Fragment key={`${signinKey}:left`}><LeftList mod={MOD} /></React.Fragment>
      <main className="main">
        <ConnectionDownBar />
        <WorkspaceAsleepBar />
        <UpdatedBar />
        {health && <HealthBanner />}
        {health && caps.updates && <UpdateBar />}
        {health && <TelemetryAsk />}
        <React.Fragment key={`${signinKey}:stage`}>
          <div className="main-stage">
            <LeftListOpener />
            {caps.shells !== false && <ShellToggle />}
            <ScreenBoundary resetKey={JSON.stringify(route)}>{downPage ? <ConnectionDownPage why={downPage} /> : <RouteView />}</ScreenBoundary>
          </div>
        </React.Fragment>
        {hasDock && !down && <React.Fragment key={`${signinKey}:dock`}><Dock ref={dock} /></React.Fragment>}
        {caps.shells !== false && <React.Fragment key={`${signinKey}:drawer`}><ShellDrawer /></React.Fragment>}
      </main>
      <React.Fragment key={`${signinKey}:status`}><StatusBar /></React.Fragment>
      {!down && <React.Fragment key={`${signinKey}:quick`}><QuickAsk /></React.Fragment>}
      {palette && <React.Fragment key={`${signinKey}:palette`}><Palette onClose={() => setPalette(false)} /></React.Fragment>}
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
