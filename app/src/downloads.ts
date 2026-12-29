import { currentSignin, daemonFetch, signinMovedSince, SigninMovedError } from "./api/client";
// Saving a file the daemon serves. A plain `<a href download>` does not work for that: the
// daemon is another origin, so browsers ignore `download` and open the URL, and the desktop
// app's webview (WKWebView on macOS) ignores `download` altogether and shows the bytes as text
// (issue 407). So the bytes are fetched first, then the desktop shell asks where to save them
// (its `save_download` command shows the system save dialog and writes the file), and a plain
// browser saves them from a blob URL, which is same-origin and so honours `download`.

type Saver = (name: string, bytes: Uint8Array, type: string) => Promise<void>;

declare global {
  interface Window {
    /** Test seam: e2e stands in for the desktop shell's save dialog with this. */
    __quarkSaveFile?: Saver;
  }
}

function saver(): Saver {
  if (typeof window !== "undefined" && window.__quarkSaveFile) return window.__quarkSaveFile;
  if (typeof window !== "undefined" && window.__TAURI_INTERNALS__) {
    return async (name, bytes) => {
      const { invoke } = await import("@tauri-apps/api/core");
      // Raw bytes as the body; the name rides in a header, percent-encoded to stay ASCII.
      await invoke("save_download", bytes, { headers: { "x-quark-file-name": encodeURIComponent(name) } });
    };
  }
  return async (name, bytes, type) => {
    const url = URL.createObjectURL(new Blob([bytes as BlobPart], type ? { type } : {}));
    const a = document.createElement("a");
    a.href = url;
    a.download = name;
    a.rel = "noopener";
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  };
}

/** Fetches `url` and saves it as `name`: the save dialog in the desktop app, a download in a browser. */
export async function saveDownload(url: string, name: string): Promise<void> {
  const askedSignin = currentSignin();
  const r = await daemonFetch(url);
  if (signinMovedSince(askedSignin)) throw new SigninMovedError();
  if (!r.ok) throw new Error(`Could not download it (${r.status}).`);
  const bytes = new Uint8Array(await r.arrayBuffer());
  if (signinMovedSince(askedSignin)) throw new SigninMovedError();
  await saver()(name, bytes, r.headers.get("content-type") ?? "");
}

/**
 * Props for an `<a>` that downloads: the address stays on `href` (hover, copy link), and a plain
 * click saves through {@link saveDownload}. `onError` hears a failed fetch or write.
 */
export function downloadLink(url: string, name: string, onError?: (e: unknown) => void) {
  return {
    href: url,
    download: name,
    onClick: (e: { preventDefault(): void; metaKey: boolean; ctrlKey: boolean; shiftKey: boolean; altKey: boolean; button: number }) => {
      if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      saveDownload(url, name).catch((err) => (onError ?? console.error)(err));
    },
  };
}
