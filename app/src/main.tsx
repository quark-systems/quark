import React from "react";
import { createRoot } from "react-dom/client";
import "./tailwind.css";
import "./styles.css";
import { App } from "./App";
import { start, getState } from "./store";
import { terminalText } from "./terminal";
import { initTheme } from "./theme";
import { initRemote } from "./remote";
import { initConnections } from "./connections";

initTheme();
initRemote();
initConnections();
void start();
// Automation handle for the end-to-end tests.
(window as any).__quark = { getState, terminalText };
createRoot(document.getElementById("root")!).render(<App />);
