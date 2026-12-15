import React from "react";
import { createRoot } from "react-dom/client";
// The app's tokens, element defaults and utilities, which the shared parts in ../ui are drawn with.
import "../tailwind.css";
import "../styles.css";
import { ToastProvider } from "../ui";
import { initTheme } from "../theme";
import { Console } from "./Console";

initTheme();

createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {/* Toasts sit at the bottom left of the page area, clear of the nav. */}
    <ToastProvider viewportClassName="bottom-6 left-[272px]"><Console /></ToastProvider>
  </React.StrictMode>,
);
