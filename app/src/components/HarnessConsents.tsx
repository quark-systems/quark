// One-time agreements a harness asks for on each new machine (IBM Bob's license). A person
// reads and accepts one here, where the harness is turned on (Connect an agent, Accounts);
// Quark then writes it on every machine before the harness starts, so no worker stops on it.
// Quark never accepts one by itself.
import { useEffect, useState } from "react";
import { api, HarnessConsent, HarnessInfo } from "../api";
import { Button } from "../ui";
import { errText } from "../util";

/** The consents `h` still needs; empty once every one is accepted. */
export function pendingConsents(h: HarnessInfo | undefined): HarnessConsent[] {
  return (h?.consents ?? []).filter((c) => !c.given);
}

/** Each consent `harness` still needs, with its text and an Accept button. Renders nothing once all are accepted. */
export function HarnessConsents({ harness, onAccepted }: { harness: HarnessInfo; onAccepted: (h: HarnessInfo) => void }) {
  const pending = pendingConsents(harness);
  if (!pending.length) return null;
  return (
    <>
      {pending.map((c) => (
        <ConsentCard key={c.id} harness={harness} consent={c}
          onAccepted={(given) => onAccepted({ ...harness, consents: (harness.consents ?? []).map((x) => (x.id === given.id ? given : x)) })} />
      ))}
    </>
  );
}

function ConsentCard({ harness, consent, onAccepted }: { harness: HarnessInfo; consent: HarnessConsent; onAccepted: (c: HarnessConsent) => void }) {
  const [text, setText] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!consent.has_text) return;
    let live = true;
    api.harnessConsent(harness.id, consent.id).then((c) => { if (live) setText(c.text ?? null); }).catch(() => {});
    return () => { live = false; };
  }, [harness.id, consent.id, consent.has_text]);
  const accept = async () => {
    setBusy(true); setError(null);
    try {
      const c = await api.acceptHarnessConsent(harness.id, consent.id);
      onAccepted({ id: c.id, title: c.title, given: c.given, given_at: c.given_at, has_text: c.has_text });
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="connect-consent" data-testid={`consent-${harness.id}-${consent.id}`}>
      <div className="hint-line">
        {harness.name} asks you to accept the {consent.title} once before it runs. Accept it here and Quark records it
        on every machine it runs {harness.name} on, so no worker stops to ask.
      </div>
      {text && <pre className="connect-consent-text" aria-label={consent.title} tabIndex={0}>{text}</pre>}
      {consent.has_text && !text && (
        <div className="hint-line">{harness.name} isn't installed here, so its text can't be shown; it is the one {harness.name} shows on its first run.</div>
      )}
      <div className="account-add-row">
        <Button kind="primary" onClick={accept} disabled={busy}>{busy ? "Accepting…" : `Accept the ${consent.title}`}</Button>
      </div>
      {error && <div className="form-error">{error}</div>}
    </div>
  );
}
