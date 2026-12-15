import React from "react";
import { createRoot } from "react-dom/client";
// The app's tokens, element defaults and utilities, which the shared parts in ../ui are drawn with.
import "../tailwind.css";
import "../styles.css";
// Pages not yet rebuilt on the shared parts still use the design-system classes in console.css.
import "./legacy.css";
import { ToastProvider } from "../ui";
import { initTheme, SCHEME_EVENT } from "../theme";
import { Console } from "./Console";

// console.css reads the design system's tokens, which switch on data-theme; the app's switch on a class.
const sync = () => { document.documentElement.dataset.theme = document.documentElement.classList.contains("theme-light") ? "light" : "dark"; };
addEventListener(SCHEME_EVENT, sync);
initTheme();
sync();

createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {/* Toasts sit at the bottom left of the page area, clear of the nav. */}
    <ToastProvider viewportClassName="bottom-6 left-[272px]"><Console /></ToastProvider>
  </React.StrictMode>,
);
