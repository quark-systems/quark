// J2: name the Project, state the goal, add repos, pick a default agent config and a
// dispatch preset. The agent picker lists the harnesses the daemon reports as able to
// coordinate, and the config is validated before the Project is created.
import React, { useEffect, useMemo, useState } from "react";
import { Account, api, DeliveryPolicy, DispatchPreset, HarnessInfo, NotAvailable, ValidationIssue } from "../api";
import { poolsFor } from "../accounts";
import { href } from "../nav";
import { addProject, onNewSignin, useCapabilities } from "../store";
import { PickedRepo, RepoPicker, repoName } from "../components/RepoPicker";
import { Button, ButtonLink, ControlRow, Disclosure, Field, FolderPicker, Form, FormActions, FormError, OptionCards, Select, TextArea, TextInput } from "../ui";
import { errText } from "../util";
import { onCluster } from "../cloud";

/** Used until `GET /v1/harnesses` is served. */
export const FALLBACK_HARNESSES: HarnessInfo[] = [
  { id: "claude-code", name: "Claude Code" },
  { id: "codex", name: "Codex" },
  { id: "pi", name: "Pi" },
].map((h) => ({
  ...h, roles: ["coordinator", "worker"], install: { installed: true, install_hint: "" },
  models: { selection: "free_form" }, efforts: [], auth: { state: "unknown" }, transcript: true,
}));

export const PRESETS: { id: DispatchPreset; label: string; description: string }[] = [
  { id: "defaults", label: "Start from the app-wide Dispatch rules", description: "The project gets a copy of the rules in the app menu's Dispatch (Trivial, Standard, Complex and Scout unless you changed them), with candidates picked from the agents you have set up. Edit them later in Settings." },
  { id: "single", label: "Same for every worker", description: "Every worker runs the agent above, at the effort above." },
  { id: "light_trivial", label: "Low effort for small edits", description: "Renames, typo fixes and one-line changes run at low effort, which is faster and cheaper. Everything else runs as above." },
];

/** Whether a worker could start with `h`: installed, and signed in (an enabled account with a
 * credential, or the harness's own sign-in when it has no accounts). Mirrors quarkd's check. */
export function agentReady(h: HarnessInfo, accounts: Account[]): boolean {
  if (!h.install.installed || !h.roles.includes("worker")) return false;
  const mine = accounts.filter((a) => a.harness === h.id);
  if (!mine.length) return h.auth.state !== "not_configured";
  return mine.some((a) => a.enabled !== false && !a.removing && a.health.state !== "not_configured");
}

let seeded: PickedRepo[] = [];
onNewSignin(() => { seeded = []; });
/** Opens New project with these repositories already chosen (the Cluster welcome's Next). */
export function seedNewProject(repos: PickedRepo[]) { seeded = repos; }
function takeSeed(): PickedRepo[] { const s = seeded; seeded = []; return s; }

export function NewProject({ onCreated }: { onCreated: (id: string) => void }) {
  const caps = useCapabilities();
  const [seed] = useState(takeSeed);
  const [name, setName] = useState(seed[0] ? repoName(seed[0]) : "");
  const [nameTyped, setNameTyped] = useState(false);
  const [goal, setGoal] = useState("");
  const [repos, setRepos] = useState<PickedRepo[]>(seed);
  const [harnesses, setHarnesses] = useState<HarnessInfo[] | null>(null);
  const [harnessesLive, setHarnessesLive] = useState(true);
  const [harness, setHarness] = useState("");
  const [model, setModel] = useState("");
  const [effort, setEffort] = useState("");
  const [pool, setPool] = useState("");
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [preset, setPreset] = useState<DispatchPreset>("defaults");
  const [delivery, setDelivery] = useState<DeliveryPolicy>("gated");
  const [workspace, setWorkspace] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [issues, setIssues] = useState<ValidationIssue[]>([]);

  useEffect(() => {
    api.harnesses()
      .then((h) => setHarnesses(h))
      .catch((e) => {
        if (!(e instanceof NotAvailable)) console.warn("harnesses", e);
        setHarnesses(FALLBACK_HARNESSES);
        setHarnessesLive(false);
      });
  }, []);

  useEffect(() => {
    // Pools are optional: an older daemon without accounts simply offers none.
    api.accounts().then(setAccounts).catch(() => setAccounts([]));
  }, []);

  // The Project's agent config runs its coordinator, so only coordinator-capable harnesses fit.
  const options = useMemo(() => (harnesses ?? []).filter((h) => h.roles.includes("coordinator")), [harnesses]);
  // A project needs at least one agent set up to run its work, as the daemon checks on create.
  const anyAgent = harnesses === null || !harnessesLive || harnesses.some((h) => agentReady(h, accounts));
  // Until you pick one, the agent is chosen for you: on a Cluster, one you've already signed in to first.
  const [harnessChosen, setHarnessChosen] = useState(false);
  useEffect(() => {
    if (harnessChosen) return;
    const mine = onCluster() ? options.find((h) => h.install.installed && accounts.some((a) => a.harness === h.id && !a.default && a.launchable)) : undefined;
    setHarness((mine ?? options.find((h) => agentReady(h, accounts)) ?? options.find((h) => h.install.installed) ?? options[0])?.id ?? "");
  }, [options, accounts, harnessChosen]);
  const current = options.find((h) => h.id === harness);
  useEffect(() => { setModel(""); setEffort(""); setPool(""); setIssues([]); }, [harness]);
  const pools = useMemo(() => poolsFor(accounts, harness), [accounts, harness]);

  const canSubmit = name.trim() !== "" && !!harness && anyAgent && !busy;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    setBusy(true); setError(null); setIssues([]);
    const agent_config = {
      harness,
      model: current?.models.selection === "automatic" ? null : model.trim() || null,
      effort: effort || null,
      ...(pool ? { pool } : {}),
    };
    try {
      try {
        const v = await api.validateAgent(agent_config, "coordinator");
        if (!v.valid) { setIssues(v.errors); return; }
      } catch (err) {
        if (!(err instanceof NotAvailable)) throw err; // older daemon: the create call validates
      }
      const p = await api.createProject({
        name: name.trim(),
        goal: goal.trim() || null,
        workspace_path: workspace.trim() || null,
        repos: repos.map((r) => ({ url: r.url })),
        agent_config,
        dispatch_preset: preset,
        delivery,
      });
      addProject(p);
      onCreated(p.id);
    } catch (err) {
      setError(errText(err));
    } finally {
      setBusy(false);
    }
  };

  const modelHint = current?.models.selection === "provider_qualified" ? "provider/model" : "Model (optional)";

  const agentHints = [
    pool && "Each task runs under one of the pool's accounts, the least busy when it starts.",
    current?.models.discovery && `Models: ${current.models.discovery}`,
    current?.models.selection === "automatic" && `${current.name} picks its model itself.`,
    !harnessesLive && "The daemon does not report installed harnesses yet, so this is a fixed list.",
    ...options.filter((h) => !h.install.installed && h.install.install_hint).map((h) => (
      <React.Fragment key={h.id}>{h.name} is not installed: <span className="mono">{h.install.install_hint}</span></React.Fragment>
    )),
  ];
  const agentErrors = [
    current?.auth.state === "not_configured" && `${current.name} is not signed in${current.auth.detail ? `: ${current.auth.detail}` : "."}`,
    ...issues.map((i) => i.message),
  ];

  const cluster = onCluster();
  const [otherAgent, setOtherAgent] = useState(false);
  const signedIn = cluster
    ? accounts.some((a) => a.harness === harness && !a.default && a.launchable)
    : current?.auth.state !== "not_configured";

  return (
    <>
      <div className="header">
        <h1>New project</h1>
        {cluster && <span className="faint">in Quark Cloud</span>}
        <span className="spacer" />
        {caps.import && <ButtonLink href={href({ name: "import" })}>Import instead</ButtonLink>}
        <ButtonLink href={href({ name: "projects" })}>Cancel</ButtonLink>
      </div>
      <div className="screen scroll">
        <Form className="new-project" onSubmit={submit} data-testid="new-project-form">
          <div className="np-section">
            <div className="np-label">Repository</div>
            <RepoPicker value={repos} localFolders={!!caps.local_paths} onChange={(v) => {
              setRepos(v);
              // Until a name is typed, the project takes its first repository's name.
              if (!nameTyped) setName(v[0] ? repoName(v[0]) : "");
            }} />
            <div className="hint-line">Your repositories on GitHub. Paste any Git URL instead, such as a public repository.</div>
          </div>

          <Field label="Project name">
            <TextInput required value={name} onChange={(e) => { setName(e.target.value); setNameTyped(e.target.value !== ""); }} placeholder="payments-api" name="name" />
          </Field>

          {!anyAgent && (
            <FormError testid="np-no-agent">
              A project needs at least one agent. Install a harness and sign in to it, then come back.{" "}
              <a href={href({ name: "accounts" })}>Set up an agent</a>
            </FormError>
          )}

          <div className="np-section">
            <div className="np-label">Coordinator agent</div>
            <div className="hint-line np-why">The coordinator is the agent that runs the project: it plans the work, starts workers, answers their questions and tells you what needs you.</div>
            {current && (
              <div className="np-agent" data-testid="np-agent">
                <div className="np-agent-text">
                  <span className="np-agent-name">{current.name}</span>
                  <span className="faint">
                    {cluster ? "Approved by your org" : current.install.installed ? `Installed${current.install.version ? ` · ${current.install.version}` : ""}` : "Not installed"}
                    {" · "}{signedIn ? "signed in as you" : cluster ? "you'll sign in once the project is made" : "not signed in"}
                  </span>
                </div>
              </div>
            )}
            {!otherAgent ? (
              <div className="hint-line">
                Workers use it too, until you give the project dispatch rules that pick other agents for some work.{" "}
                <a href="#" onClick={(e) => { e.preventDefault(); setOtherAgent(true); }}>Use another agent</a>
              </div>
            ) : (
              <Field group label="Agent" hint={agentHints.filter(Boolean)} error={agentErrors.filter(Boolean)}>
                <ControlRow>
                  <Select value={harness} onValueChange={(v) => { setHarnessChosen(true); setHarness(v); }} aria-label="Harness" disabled={!harnesses}>
                    {!harnesses && <option>Loading…</option>}
                    {options.map((h) => (
                      <option key={h.id} value={h.id} disabled={!h.install.installed}>
                        {h.name}{h.install.version ? ` ${h.install.version}` : ""}{h.install.installed ? "" : " (not installed)"}
                      </option>
                    ))}
                  </Select>
                  {current?.models.selection !== "automatic" && (
                    <TextInput value={model} onChange={(e) => setModel(e.target.value)} placeholder={modelHint} aria-label="Model" />
                  )}
                  {current && current.efforts.length > 0 && (
                    <Select value={effort} onValueChange={setEffort} aria-label="Effort">
                      <option value="">Default effort</option>
                      {current.efforts.map((x) => <option key={x} value={x}>{x}</option>)}
                    </Select>
                  )}
                  {pools.length > 0 && (
                    <Select value={pool} onValueChange={setPool} aria-label="Account pool">
                      <option value="">Default account</option>
                      {pools.map((p) => <option key={p} value={p}>Pool: {p}</option>)}
                    </Select>
                  )}
                </ControlRow>
              </Field>
            )}
            {!otherAgent && issues.length > 0 && <FormError>{issues.map((i) => i.message).join(" ")}</FormError>}
          </div>

          <Disclosure summary="More options">
            <Field label="Goal" hint="The coordinator plans against it.">
              <TextArea rows={3} value={goal} onChange={(e) => setGoal(e.target.value)} name="goal"
                placeholder="What this Project should achieve, in a sentence or two." />
            </Field>
            <Field group label="Workers" hint="You can give this project its own rules later in Settings, under Dispatch.">
              <OptionCards name="preset" value={preset} onChange={setPreset}
                options={PRESETS.map((p) => ({ value: p.id, label: p.label, description: p.description }))} />
            </Field>
            <Field label="Delivery">
              <Select value={delivery} onValueChange={(v) => setDelivery(v as DeliveryPolicy)} aria-label="Delivery">
                <option value="gated">Gated: changes pass the verification gates before a PR</option>
                <option value="direct">Direct: workers open PRs directly; CI is the only check</option>
              </Select>
            </Field>
            {caps.local_paths && (
              <Field group label="Workspace folder" hint="Leave empty and Quark creates a new workspace for this project.">
                <FolderPicker value={workspace} onChange={setWorkspace} title="Use an existing workspace folder" label="Workspace path" />
              </Field>
            )}
          </Disclosure>

          {error && <FormError>{error}</FormError>}
          <FormActions>
            {cluster && <span className="faint np-note">A cloud project takes about a minute to set up.</span>}
            <Button kind="primary" type="submit" disabled={!canSubmit}>{busy ? "Creating…" : "Create project"}</Button>
          </FormActions>
        </Form>
      </div>
    </>
  );
}
