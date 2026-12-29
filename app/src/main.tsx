import React from "react";
import { createRoot } from "react-dom/client";
import "./tailwind.css";
import "./styles.css";
import { App } from "./App";
import { start, getState, subscribe } from "./store";
import { terminalText } from "./terminal";
import { initTheme } from "./theme";
import { initRemote } from "./remote";
import { initConnections, reportConnectionState } from "./connections";
import { connectionId } from "./api/client";
import { startActivityPings } from "./activity";
import { watchWebSession } from "./webSession";
import { startAwayWatch } from "./away";
import { watchParts } from "./parts";

watchParts();
initTheme();
initRemote();
initConnections();
// What this window sees of its connection, for QuarkBar and the other windows.
subscribe(() => {
  const s = getState();
  const signIn = connectionId() !== "local";
  if (s.authExpired) reportConnectionState({ signed_in: false });
  else if (s.asleep) reportConnectionState({ asleep: true });
  else if (s.connected) {
    const projects = Object.values(s.projects).filter((p) => !p.archived_at).length;
    reportConnectionState({ asleep: false, last_error: null, projects, ...(signIn ? { signed_in: true } : {}) });
  } else if (s.error && !s.health) reportConnectionState({ last_error: s.error });
});
watchWebSession();
void start();
startActivityPings();
startAwayWatch();
// Automation handle for the end-to-end tests.
(window as any).__quark = { getState, terminalText };
createRoot(document.getElementById("root")!).render(<App />);
