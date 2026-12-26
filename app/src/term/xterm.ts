import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
// Pinned to an xterm 6.1 beta set. Older releases can lose or garble a terminal's characters until
// the app restarts: addon-webgl 0.19 leaves a stale glyph texture after its atlas merges pages, and
// betas before 0.20.0-beta.333 reuse the shared glyph atlas wiped by a GPU process restart. Move
// back to a stable release once 6.1 ships.
import { WebglAddon } from "@xterm/addon-webgl";
import { AdapterCallbacks, AdapterOptions, TermAdapter, minimumContrast, terminalTheme } from "./types";
import { cssColor, isLight, SCHEME_EVENT } from "../theme";

// The spinner fallback (see types.ts): register it here, in the on-demand part,
// and wait for it in open() before xterm measures its cells, so a late load
// never shifts them. The asset is bundled with this part.
const spinnerFace = typeof FontFace !== "undefined" && typeof document !== "undefined"
  ? new FontFace("Quark Spinner", `url(${new URL("./spinner.ttf", import.meta.url).href})`)
  : null;
if (spinnerFace && document.fonts) document.fonts.add(spinnerFace);

async function spinnerFontReady(): Promise<void> {
  if (!spinnerFace || !document.fonts) return;
  try { await spinnerFace.load(); } catch { /* a missing fallback only costs the spinner glyphs */ }
}

// Open terminals repaint when the light/dark scheme changes.
const live = new Set<Terminal>();
const themeNow = () => terminalTheme(isLight(), cssColor);
if (typeof window !== "undefined") {
  window.addEventListener(SCHEME_EVENT, () => {
    const t = themeNow(), ratio = minimumContrast(isLight());
    for (const term of live) { term.options.theme = t; term.options.minimumContrastRatio = ratio; }
  });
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
      await spinnerFontReady();
      term.open(host);
      if (o.renderer !== "dom") {
        try {
          const gl = new WebglAddon();
          gl.onContextLoss(() => { gl.dispose(); kind = "xterm-dom"; });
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
