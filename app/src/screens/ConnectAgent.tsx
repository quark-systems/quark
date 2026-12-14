// Connect an agent, on a Quark Cluster (the Setup-agent board): every agent signs in as the
// person; the org's admins choose which agents are allowed and which ways in each may use.
// Agents the org approved come first, each with a button per way in, then the ones this Cluster
// can't take yet, then the ones the org doesn't allow. A sign-in added here is the person's own:
// only their Projects' work runs under it.
import React, { useMemo, useState } from "react";
import { Account, AgentPolicy, api, HarnessInfo } from "../api";
import { connectChoices, type AgentChoice } from "../agentCatalog";
import type { SignInWay } from "../accounts";
import { setAccounts } from "../store";
import { errText } from "../util";
import { Button } from "../ui";
import { HarnessConsents, pendingConsents } from "../components/HarnessConsents";

export function ConnectAgent({ harnesses, accounts, policies, keychain }: {
  harnesses: HarnessInfo[]; accounts: Account[]; policies: AgentPolicy[]; keychain: boolean;
}) {
  const org = "your org";
  const c = useMemo(() => connectChoices(harnesses, policies, accounts, { keychain, org }), [harnesses, policies, accounts, keychain]);
  const [open, setOpen] = useState<{ harness: string; way: SignInWay } | null>(null);
  if (!harnesses.length) return null;
  return (
    <section className="connect-agent" data-testid="connect-agent">
      <h2 className="connect-title">Connect an agent</h2>
      <p className="faint">
        Every agent signs in as you. Your org's admins choose which agents are allowed, and which ways of signing in
        each one may use; they never add or change your sign-in. A sign-in you add is yours: only your Projects run under it.
      </p>
      {c.ready.length > 0 && <div className="connect-label">Approved · ready to use</div>}
      {c.ready.map((a) => (
        <div key={a.harness} className={"connect-card" + (open?.harness === a.harness ? " open" : "")} data-testid={`connect-${a.harness}`}>
          <div className="connect-head">
            <span className="connect-name">{a.name}</span>
            {a.accounts > 0 && <span className="faint">{a.accounts} connected</span>}
            <span className="spacer" />
            {a.ways.filter((w) => !w.usable).map((w) => <span key={w.way} className="faint small">{w.label}: {w.why}</span>)}
          </div>
          <div className="connect-ways">
            {a.ways.filter((w) => w.usable).map((w, i) => (
              <Button key={w.way} kind={i === 0 ? "primary" : "secondary"}
                onClick={() => setOpen({ harness: a.harness, way: w.way })}>
                {w.way === "subscription" ? `Sign in with your ${w.label}` : `Use your ${w.label}`}
              </Button>
            ))}
          </div>
          {open?.harness === a.harness && (
            <SignIn agent={a} way={open.way} harness={harnesses.find((h) => h.id === a.harness)!} onDone={() => setOpen(null)} />
          )}
        </div>
      ))}
      {!c.ready.length && <div className="hint-line" data-testid="no-agent-allowed">No agent can be signed in to here yet. Your org's admins choose agents in Quark Cloud's console settings.</div>}
      {c.unavailable.length > 0 && <div className="connect-label">Allowed, not available here yet</div>}
      {c.unavailable.map((a) => (
        <div key={a.harness} className="connect-card dim">
          <div className="connect-head"><span className="connect-name">{a.name}</span><span className="faint">{a.reason}</span></div>
        </div>
      ))}
      {c.notAllowed.length > 0 && <div className="connect-label">Not allowed in your org</div>}
      {c.notAllowed.map((a) => (
        <div key={a.harness} className="connect-card dim">
          <div className="connect-head"><span className="connect-name">{a.name}</span><span className="faint">An admin hasn't approved this agent</span></div>
        </div>
      ))}
    </section>
  );
}

/** Pasting the token from a subscription, or an API key; kept in the Cluster's secret store. */
function SignIn({ agent, way, harness: given, onDone }: { agent: AgentChoice; way: SignInWay; harness: HarnessInfo; onDone: () => void }) {
  // A one-time agreement the agent asks for (IBM Bob's license) is accepted here, before signing in.
  const [harness, setHarness] = useState(given);
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const bad = /[\s"\\]/.test(value.trim());
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!value.trim() || bad) return;
    setBusy(true); setError(null);
    try {
      await api.addAccount(way === "api_key"
        ? { harness: agent.harness, label: "Mine", api_key: value.trim(), pools: [] }
        : { harness: agent.harness, label: "Mine", token: value.trim(), pools: [] });
      setAccounts(await api.accounts());
      onDone();
    } catch (err) {
      setError(errText(err));
    } finally {
      setBusy(false);
    }
  };
  if (pendingConsents(harness).length) {
    return (
      <div className="connect-sign-in">
        <HarnessConsents harness={harness} onAccepted={setHarness} />
        <div className="account-add-row"><Button onClick={onDone}>Cancel</Button></div>
      </div>
    );
  }
  return (
    <form className="connect-sign-in" onSubmit={submit} data-testid="connect-sign-in">
      {way === "subscription" ? (
        <div className="hint-line">
          On your own computer, run <span className="mono">{harness.host_token_command ?? "the agent's token command"}</span>,
          sign in with your subscription, and paste the token it prints.
        </div>
      ) : (
        <div className="hint-line">Paste your own key ({harness.key_env ?? "API key"}).</div>
      )}
      <div className="account-add-row">
        <input type="password" autoComplete="off" value={value} onChange={(e) => setValue(e.target.value)} autoFocus
          placeholder={way === "subscription" ? "Paste the token" : "Paste your API key"} aria-label={way === "subscription" ? "Token" : "API key"}
          className={bad ? "invalid" : ""} />
        <Button kind="primary" type="submit" disabled={busy || !value.trim() || bad}>{busy ? "Connecting…" : "Connect"}</Button>
        <Button onClick={onDone}>Cancel</Button>
      </div>
      {bad && <div className="field-error">It has no spaces, quotes or backslashes.</div>}
      <div className="hint-line">Kept in the Quark Cluster's secret store, never in Quark's database or logs. Only your Projects use it.</div>
      {error && <div className="form-error">{error}</div>}
    </form>
  );
}
