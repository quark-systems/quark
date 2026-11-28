import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
// Pinned to an xterm 6.1 beta set: 6.0 / addon-webgl 0.19 can leave a stale glyph texture on the
// GPU after its glyph atlas merges pages, so long-running terminals lose or garble characters
// until the app restarts. Move back to a stable release once 6.1 ships.
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import { AdapterCallbacks, AdapterOptions, TermAdapter, minimumContrast, terminalTheme } from "./types";
import { cssColor, isLight, SCHEME_EVENT } from "../theme";

// Open terminals repaint when the light/dark scheme changes.
const live = new Set<Terminal>();
const themeNow = () => terminalTheme(isLight(), cssColor);
if (typeof window !== "undefined") {
  window.addEventListener(SCHEME_EVENT, () => {
    const t = themeNow(), ratio = minimumContrast(isLight());
    for (const term of live) { term.options.theme = t; term.options.minimumContrastRatio = ratio; }
  });
}

// A WebGL context that comes back after a loss (WebKit restarted its GPU process) reuses the glyph atlas that every terminal with the same font shares, but
// the restart also wiped that atlas's canvases. Every glyph drawn before it then renders blank until
// the app restarts, while new glyphs draw fine: a worker's screen keeps its layout and colors with
// most of its text missing. Rebuild the shared atlas once the addon has set itself up again.
// (@xterm/addon-webgl 0.20.0-beta.333 retires the wiped atlas itself; drop this once on it.)
export function rebuildGlyphAtlases() {
  for (const term of live) term.clearTextureAtlas();
}
if (typeof document !== "undefined") {
  // Capture: the event does not bubble. Deferred so the addon's own restore handler runs first.
  document.addEventListener("webglcontextrestored", () => setTimeout(rebuildGlyphAtlases), true);
}

export function createXterm(o: AdapterOptions, cb: AdapterCallbacks): TermAdapter {
  const term = new Terminal({
    cols: o.cols, rows: o.rows, fontFamily: o.fontFamily, fontSize: o.fontSize, lineHeight: o.lineHeight,
    scrollback: 5000, theme: themeNow(), minimumContrastRatio: minimumContrast(isLight()), allowTransparency: true, allowProposedApi: true, cursorBlink: false,
    disableStdin: true,
  });
  live.add(term);
  const dispose = term.dispose.bind(term);
  term.dispose = () => { live.delete(term); dispose(); };
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.onData(cb.onData);
  term.onBinary(cb.onData);
  term.onResize(({ cols, rows }) => cb.onResize(cols, rows));
  let kind = o.renderer === "dom" ? "xterm-dom" : "xterm-webgl";
  let el: HTMLElement | undefined;
  return {
    get kind() { return kind; },
    async open(host) {
      el = host;
      term.open(host);
      if (o.renderer !== "dom") {
        try {
          const gl = new WebglAddon();
          // Not restored: draw this one with the DOM renderer, and rebuild the atlas the others share.
          gl.onContextLoss(() => { gl.dispose(); kind = "xterm-dom"; rebuildGlyphAtlases(); });
          term.loadAddon(gl);
        } catch (e) { console.warn("webgl addon failed", e); kind = "xterm-dom"; }
      }
    },
    write(bytes) { term.write(bytes); },
    resize(cols, rows) { if (cols !== term.cols || rows !== term.rows) term.resize(cols, rows); },
    // A hidden terminal (another work-pane tab is showing) keeps its size until it is shown again.
    fit() { if (!el?.offsetWidth) return; try { fit.fit(); } catch { /* not laid out */ } },
    focus() { term.focus(); },
    setInput(on) { term.options.disableStdin = !on; },
    text() {
      const b = term.buffer.active, lines: string[] = [];
      for (let i = 0; i < b.length; i++) lines.push(b.getLine(i)?.translateToString(true) ?? "");
      return lines.join("\n");
    },
    raw() { return term; },
  };
}
