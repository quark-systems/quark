// A token Quark keeps for an account (its host token) or a project (its GitHub token).
// The token itself never comes back from quarkd: once kept, only its last four characters and when it was set show,
// with Replace and Forget.
import React, { useState } from "react";
import { KeptCredential } from "../api";
import { PLACE } from "../secrets";
import { ago, errText } from "../util";
import { Button, FormError, TextInput } from "../ui";

/** Tokens are one word; quarkd refuses spaces, quotes and backslashes. */
export function badToken(t: string): boolean {
  return /[\s"\\]/.test(t.trim());
}

/** How a kept token reads: "Kept in your Keychain, ends in 1234, set 3 days ago". */
export function keptText(k: KeptCredential): string {
  return `Kept${k.kept_in ? ` in ${PLACE[k.kept_in]}` : ""}, ends in ${k.hint}, set ${ago(k.set_at)}`;
}

export function KeptToken({ kept, what, placeholder, onSave, onForget, testId }: {
  kept: KeptCredential | null | undefined;
  /** What the token is, for labels: "host token", "GitHub token". */
  what: string;
  placeholder?: string;
  onSave: (token: string) => Promise<void>;
  onForget: () => Promise<void>;
  testId: string;
}) {
  const [editing, setEditing] = useState(false);
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const bad = badToken(token);
  const run = async (f: () => Promise<void>) => {
    setBusy(true); setErr(null);
    try { await f(); setEditing(false); setToken(""); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <div className="kept-token" data-testid={testId}>
      {editing ? (
        <form className="kept-token-row ph-no-capture" ph-no-capture="" onSubmit={(e) => { e.preventDefault(); if (token.trim() && !bad) void run(() => onSave(token.trim())); }}>
          <TextInput mono autoFocus type="password" value={token} onChange={(e) => setToken(e.target.value)}
            placeholder={placeholder} aria-label={what} autoComplete="off" invalid={bad} style={{ minWidth: 240 }}
            data-testid={`${testId}-input`} />
          <Button kind="primary" type="submit" disabled={busy || !token.trim() || bad} data-testid={`${testId}-save`}>Save</Button>
          <Button disabled={busy} onClick={() => { setEditing(false); setToken(""); }}>Cancel</Button>
        </form>
      ) : (
        <div className="kept-token-row">
          <span className={kept ? "" : "faint"} data-testid={`${testId}-state`}>{kept ? keptText(kept) : `No ${what}`}</span>
          <Button disabled={busy} onClick={() => setEditing(true)} data-testid={`${testId}-set`}>{kept ? "Replace" : `Set ${what}`}</Button>
          {kept && <Button disabled={busy} onClick={() => void run(onForget)} data-testid={`${testId}-forget`}>Forget</Button>}
        </div>
      )}
      {bad && <FormError>A token is one word: no spaces, quotes or backslashes.</FormError>}
      {err && <FormError>{err}</FormError>}
    </div>
  );
}
