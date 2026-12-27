// A Mermaid diagram, drawn by Mermaid (loaded only when a diagram shows) in its strict security
// level with plain-text labels, then shown through an <img>, so nothing in the source can run.
import React, { useEffect, useState } from "react";
import { PartError, loadPart, partError } from "../../parts";
import { isLight } from "../../theme";
import { Button, EmptyState } from "../../ui";

let seq = 0;
type MermaidApi = typeof import("mermaid").default;
let loading: Promise<MermaidApi> | null = null;

function load(): Promise<MermaidApi> {
  loading ??= loadPart(() => import("mermaid"), "default").catch((e) => { loading = null; throw e; });
  return loading.then((m) => {
    // Every time, so a diagram follows the app's current appearance.
    // Mermaid 13 draws labels as SVG text only, so plain-text labels are the default
    // (the old htmlLabels: false options were removed in 13).
    m.initialize({
      startOnLoad: false, securityLevel: "strict", theme: isLight() ? "default" : "dark",
      fontFamily: "inherit",
    });
    return m;
  });
}

/** Mermaid source as an SVG string, or the parse error; `notLoaded` when Mermaid itself is missing. */
export async function renderMermaid(source: string): Promise<{ svg: string } | { error: string; notLoaded?: boolean }> {
  try {
    const m = await load();
    const { svg } = await m.render(`quark-mermaid-${++seq}`, source);
    return { svg };
  } catch (cause) {
    // Mermaid loads each kind of diagram on demand too.
    const e = await partError(cause);
    if (e instanceof PartError) return { error: e.message, notLoaded: true };
    return { error: e instanceof Error ? e.message : String(e) };
  }
}

export function MermaidDiagram({ source, title }: { source: string; title: string }) {
  const [out, setOut] = useState<{ url: string } | { error: string; notLoaded?: boolean } | null>(null);
  const [tried, setTried] = useState(0);
  useEffect(() => {
    let live = true, url: string | null = null;
    setOut(null);
    renderMermaid(source).then((r) => {
      if (!live) return;
      if ("error" in r) { setOut(r); return; }
      url = URL.createObjectURL(new Blob([r.svg], { type: "image/svg+xml" }));
      setOut({ url });
    });
    return () => { live = false; if (url) URL.revokeObjectURL(url); };
  }, [source, tried]);
  if (!out) return <div className="empty">Drawing…</div>;
  if ("error" in out && out.notLoaded) {
    return (
      <div role="alert">
        <EmptyState title="The diagram didn't load" testid="artifact-mermaid-not-loaded" action={<Button onClick={() => setTried((n) => n + 1)}>Retry</Button>}>
          {out.error}
        </EmptyState>
      </div>
    );
  }
  if ("error" in out) {
    return (
      <div className="artifact-mermaid-error" data-testid="artifact-mermaid-error">
        <p>This diagram does not parse: {out.error}</p>
        <pre className="artifact-code">{source}</pre>
      </div>
    );
  }
  return <img className="artifact-image artifact-diagram" src={out.url} alt={title} data-testid="artifact-diagram" />;
}
