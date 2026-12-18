// Cloud accounts: the AWS accounts agents may reach. Quark stores no keys. An admin creates a role
// in their AWS account that trusts only this org on Quark Cloud, gives Quark its ARN, and says who
// may use it; agents then get short-lived access through that role. A person has nothing to
// connect: Your account shows the accounts their orgs let them use.
import React, { useCallback, useEffect, useRef, useState } from "react";
import { Badge, Banner, Button, ButtonLink, Dialog, Field, Icon, IconButton, Menu, OptionCards, PersonMark, Spinner, StatePill, TextArea, TextInput, useToast } from "../ui";
import { api, ApiError, type AwsSetup, type CloudAccount, type CloudOrg, type MyCloudAccount, type OrgMember } from "./api";
import { CLOUD_NAME, CloudMark, type CloudProvider } from "./cloudMarks";
import { nameList } from "./Agents";
import { SectionHead } from "./kit";

/** An AWS account id as typed, digits only: "4418 0932 4821" is "441809324821". */
export const accountDigits = (typed: string) => typed.replace(/[\s-]/g, "");
export const accountOk = (typed: string) => /^\d{12}$/.test(accountDigits(typed));
/** "…4821": enough of an account id to tell two apart. */
export const accountTail = (account: string) => `…${account.slice(-4)}`;
/** A role's own name from its ARN: "arn:aws:iam::441809324821:role/team/QuarkAgents" is "QuarkAgents". */
export function roleName(arn: string): string {
  const path = arn.split(":role/")[1] ?? arn;
  return path.split("/").pop() || arn;
}
/** Whether a role ARN is in `account` under `path` (a role in Quark's own account must be under /quark-agents/). */
export const arnUnderPath = (typed: string, account: string, path: string) =>
  typed.trim().startsWith(`arn:aws:iam::${account}:role${path}`);
/** The AWS CLI command that creates a role in Quark's own account. The AWS console can't set a role's path, so
 *  the dialog hands the admin this instead of a link: the role under `role_path`, tagged, trusting only this org. */
export function ownRoleCommand(trustPolicy: unknown, own: { role_path: string; role_tag: Record<string, string> }, name = "QuarkAgents"): string {
  const quote = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`;
  const tags = Object.entries(own.role_tag).map(([k, v]) => quote(`Key=${k},Value=${v}`)).join(" ");
  return [
    `aws iam create-role --role-name ${name} --path ${own.role_path} \\`,
    `  --tags ${tags} \\`,
    `  --assume-role-policy-document ${quote(JSON.stringify(trustPolicy))}`,
  ].join("\n");
}
export const arnOk = (typed: string) => /^arn:aws[a-z-]*:iam::\d{12}:role\/[\w+=,.@\/-]+$/.test(typed.trim());

/** The most roles an account may let agents pass (Quark Cloud's MAX_PASS_ROLES). */
export const MAX_PASS_ROLES = 10;

/** Roles to pass as typed, one ARN a line (or comma separated): trimmed, blanks and repeats dropped. */
export function passRolesTyped(typed: string): string[] {
  return [...new Set(typed.split(/[\s,]+/).map((r) => r.trim()).filter(Boolean))];
}

/** What is wrong with the roles typed to pass with an account in `account`, or null. */
export function passRolesProblem(roles: string[], account: string, agentPath: string): string | null {
  if (roles.length > MAX_PASS_ROLES) return `At most ${MAX_PASS_ROLES} roles.`;
  const bad = roles.find((r) => !arnOk(r) || !r.startsWith(`arn:aws:iam::${account}:role/`));
  if (bad) return `${bad} isn't a role in account ${account}. A role ARN looks like arn:aws:iam::${account}:role/my-role.`;
  const agents = roles.find((r) => arnUnderPath(r, account, agentPath));
  if (agents) return `${roleName(agents)} is under ${agentPath}, which agents may pass already.`;
  return null;
}

/** One line on a cloud account: "Account …4821 · role QuarkAgents · everyone may use it · may pass 2 roles". */
export function cloudAccountLine(a: CloudAccount, names: (ids: string[]) => string[]): string {
  const who = a.everyone ? "everyone may use it"
    : a.people ? (a.people.length ? `${nameList(names(a.people))} only` : "nobody may use it yet")
    : a.may_use ? "you may use it" : "only some people may use it";
  const pass = a.pass_roles?.length ? [`may pass ${a.pass_roles.length === 1 ? roleName(a.pass_roles[0]) : `${a.pass_roles.length} roles`}`] : [];
  return [`Account ${accountTail(a.account)}`, `role ${roleName(a.role_arn)}`, who, ...pass].join(" · ");
}

/** Why Quark Cloud refused a new account, in words. */
export function accountRefusal(e: unknown, account: string): string {
  if (e instanceof ApiError) {
    if (e.code === "refused") return "AWS refused the role. Check that its trust policy is the one from this dialog, then try again.";
    if (e.code === "exists") return "This role is already added for the org.";
    if (e.code === "own_account") return e.message;
    if (e.status === 400) return `That role isn't in account ${accountDigits(account)}. Check the account ID and the role ARN.`;
  }
  return e instanceof Error ? e.message : String(e);
}

const rowClass = "flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5";
const box = "rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line";

function Row({ provider, name, status, children, testid }: { provider: CloudProvider; name: string; status: React.ReactNode; children?: React.ReactNode; testid?: string }) {
  return (
    <div data-testid={testid} className={rowClass}>
      <span className="grid size-7 flex-none place-items-center"><CloudMark provider={provider} /></span>
      <div className="flex min-w-[200px] flex-1 flex-col">
        <span className="truncate font-semibold">{name}</span>
        <span className="text-s text-dim wrap-anywhere">{status}</span>
      </div>
      <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">{children}</div>
    </div>
  );
}

async function copyText(text: string, done: string, toast: (m: string) => void) {
  try { await navigator.clipboard.writeText(text); toast(done); }
  catch { toast("Couldn't copy. Your browser blocked the clipboard."); }
}

async function copyPolicy(setup: AwsSetup | null, toast: (m: string) => void) {
  if (!setup) return;
  try { await navigator.clipboard.writeText(JSON.stringify(setup.trust_policy, null, 2)); toast("Trust policy copied"); }
  catch { toast("Couldn't copy. Your browser blocked the clipboard."); }
}

/** Who may use an account: everyone in the org, or the people ticked. */
function WhoMayUse({ everyone, setEveryone, people, setPeople, members }: {
  everyone: boolean; setEveryone: (v: boolean) => void; people: string[]; setPeople: (v: string[]) => void; members: OrgMember[];
}) {
  return (
    <Field label="Who may use it" group>
      <OptionCards name="who-may-use" value={everyone ? "everyone" : "some"} onChange={(v) => setEveryone(v === "everyone")}
        options={[{ value: "everyone", label: "Everyone in the org" }, { value: "some", label: "Only people I choose" }]} />
      {!everyone && (
        <ul className="m-0 flex max-h-[180px] list-none flex-col overflow-auto rounded-m border border-line p-0 [&>*+*]:border-t [&>*+*]:border-line" data-testid="cloud-people">
          {members.map((m) => (
            <li key={m.user.id}>
              <label className="flex cursor-pointer items-center gap-2.5 px-3 py-2">
                <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={people.includes(m.user.id)}
                  onChange={(e) => setPeople(e.target.checked ? [...people, m.user.id] : people.filter((p) => p !== m.user.id))} />
                <PersonMark name={m.user.name} login={m.user.login} avatarUrl={m.user.avatar_url} size={18} />
                <span className="min-w-0 flex-1 truncate">{m.user.name}</span>
              </label>
            </li>
          ))}
        </ul>
      )}
    </Field>
  );
}

type Ask = { kind: "add" } | { kind: "settings" | "remove" | "needs"; account: CloudAccount };

/**
 * The org's cloud accounts, a section of the Connections page. Renders nothing on a Quark Cloud
 * that doesn't offer cloud accounts yet.
 */
export function OrgCloudAccounts({ org }: { org: CloudOrg }) {
  const toast = useToast();
  const [data, setData] = useState<{ accounts: CloudAccount[]; coming: string[]; ready: boolean } | null>(null);
  const [setup, setSetup] = useState<AwsSetup | null>(null);
  const [members, setMembers] = useState<OrgMember[]>([]);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [checking, setChecking] = useState<string | null>(null);
  const [still, setStill] = useState(false);
  const load = useCallback(async () => {
    try { setData(await api.cloudAccounts(org.id)); } catch { /* No cloud accounts on this Quark Cloud. */ }
  }, [org.id]);
  useEffect(() => {
    void load();
    void api.awsSetup(org.id).then(setSetup, () => setSetup(null));
    void api.members(org.id).then(setMembers, () => setMembers([]));
  }, [load, org.id]);

  if (!data?.ready) return null;
  const names = (ids: string[]) => ids.map((id) => members.find((m) => m.user.id === id)?.user.name ?? "Someone who left");
  const account = ask && "account" in ask ? ask.account : null;
  const again = async (a: CloudAccount, quiet = false) => {
    setChecking(a.id); setStill(false);
    try {
      const now = await api.checkCloudAccount(org.id, a.id);
      await load();
      if (now.state === "working") { toast(`${a.name} is working again`); setAsk(null); } else if (quiet) setStill(true); else setAsk({ kind: "needs", account: now });
    } catch (e) { toast(e instanceof Error ? e.message : String(e)); } finally { setChecking(null); }
  };
  const coming = data.coming.filter((c): c is CloudProvider => c in CLOUD_NAME);

  return (
    <section className="flex flex-col gap-2.5" aria-labelledby="conn-clouds" data-testid="cloud-accounts">
      <SectionHead id="conn-clouds" note="Agents get short-lived access through a role. No keys are stored."
        right={setup ? <Button className="h-7 px-2.5 text-s" onClick={() => setAsk({ kind: "add" })} data-testid="cloud-add">Add an AWS account</Button> : undefined}>Cloud accounts</SectionHead>
      <div className={box}>
        {data.accounts.map((a) => (
          <Row key={a.id} provider="aws" name={`AWS · ${a.name}`} status={cloudAccountLine(a, names)} testid="cloud-account">
            {a.state === "refused" ? (
              <>
                <button type="button" onClick={() => setAsk({ kind: "needs", account: a })} aria-label={`${a.name} needs you: what to do`} data-testid="cloud-needs"
                  className="cursor-pointer rounded-full border-0 bg-transparent p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"><StatePill state="needs" label="Needs you" /></button>
                <Button aria-busy={checking === a.id || undefined} onClick={() => { if (!checking) void again(a); }}>{checking === a.id ? "Checking…" : "Check again"}</Button>
              </>
            ) : <StatePill state="done" label="Working" />}
            <Menu label={`More for ${a.name}`} align="end" groups={[
              { actions: [{ label: "Settings…", onSelect: () => setTimeout(() => setAsk({ kind: "settings", account: a }), 0) }] },
              { actions: [{ label: "Remove…", danger: true, testid: "cloud-remove", onSelect: () => setTimeout(() => setAsk({ kind: "remove", account: a }), 0) }] },
            ]} trigger={<IconButton label={`More for ${a.name}`} data-testid="cloud-more"><Icon name="more" size={16} /></IconButton>} />
          </Row>
        ))}
        {data.accounts.length === 0 && (
          <Row provider="aws" name="AWS" testid="cloud-none"
            status={setup ? "No account yet. Add one so agents can reach AWS for the projects that need it." : "No account yet."} />
        )}
        {coming.length > 0 && (
          <div className={rowClass} data-testid="cloud-coming">
            <span className="flex flex-none items-center gap-1.5">{coming.map((c) => <CloudMark key={c} provider={c} />)}</span>
            <div className="flex min-w-[200px] flex-1 flex-col">
              <span className="truncate font-semibold">{nameList(coming.map((c) => CLOUD_NAME[c]))}</span>
              <span className="text-s text-dim">Not on Quark Cloud yet</span>
            </div>
            <Badge>Coming</Badge>
          </div>
        )}
      </div>

      {ask?.kind === "add" && setup && <AddAccount org={org} setup={setup} members={members} onClose={() => setAsk(null)} added={async (name) => { await load(); toast(`${name} is added`); }} />}
      {ask?.kind === "settings" && account && <AccountSettings org={org} account={account} members={members} setup={setup} onClose={() => setAsk(null)} saved={async () => { await load(); toast("Saved"); }} />}

      <Dialog open={ask?.kind === "remove"} onOpenChange={(o) => { if (!o) setAsk(null); }} danger testid="cloud-remove-dialog"
        title={account ? `Remove ${account.name}?` : ""} keep="Keep the account" action="Remove account" running="Removing…"
        consequences={account ? [`Agents in projects that use ${account.name} can no longer reach AWS.`, "The role stays in AWS until you delete it there.", "Adding the account again restores access."] : undefined}
        onAction={async () => { if (!account) return; await api.removeCloudAccount(org.id, account.id); await load(); toast(`${account.name} is removed`); }} />

      <Dialog open={ask?.kind === "needs"} onOpenChange={(o) => { if (!o) { setAsk(null); setStill(false); } }} testid="cloud-needs-dialog"
        title={account ? `${account.name} needs you` : ""} keep="Close" action="Check again" running="Checking with AWS…"
        onAction={async () => { if (!account) return; await again(account, true); return false; }}>
        {account && (
          <div className="flex flex-col gap-3">
            <Banner tone="danger" title="AWS refused the role.">The role's trust policy no longer lets Quark Cloud use it, or the role is gone.</Banner>
            <p className="m-0 text-dim">Projects that use this account cannot reach AWS until it is fixed. Nothing else is affected.</p>
            <ol className="m-0 flex list-decimal flex-col gap-1 pl-5">
              <li>Open the role <span className="font-mono text-s">{roleName(account.role_arn)}</span> in AWS account {accountTail(account.account)} and restore the trust policy.</li>
              <li>Then check again here.</li>
            </ol>
            {setup && <Button className="self-start" onClick={() => void copyPolicy(setup, toast)} data-testid="cloud-copy-policy">Copy the trust policy</Button>}
            {still && <p className="m-0 font-medium text-danger-fg" role="status" data-testid="cloud-still">AWS still refuses the role.</p>}
          </div>
        )}
      </Dialog>
    </section>
  );
}

/** Add an AWS account: name it, create the role in AWS, give its ARN (checked as it is typed), say who may use it. */
function AddAccount({ org, setup, members, onClose, added }: { org: CloudOrg; setup: AwsSetup; members: OrgMember[]; onClose: () => void; added: (name: string) => Promise<void> }) {
  const toast = useToast();
  const [name, setName] = useState("");
  const [account, setAccount] = useState("");
  /** "own": the AWS account Quark Cloud runs in, when the deployment allows it. */
  const own = setup.own_account ?? null;
  const [where, setWhere] = useState<"other" | "own">("other");
  const inOwn = where === "own" && own !== null;
  const accountTyped = inOwn ? own.account : account;
  const [arn, setArn] = useState("");
  const [check, setCheck] = useState<"idle" | "checking" | "working" | "refused" | "failed">("idle");
  /** Why Quark Cloud would not check this role at all (one in Quark's own account, say), in its words. */
  const [why, setWhy] = useState<string | null>(null);
  const [everyone, setEveryone] = useState(true);
  const [people, setPeople] = useState<string[]>([]);
  const [refused, setRefused] = useState<string | null>(null);
  const asked = useRef(0);
  // The live check: a moment after the ARN stops changing, ask Quark Cloud to assume the role.
  useEffect(() => {
    if (!arnOk(arn) || (inOwn && !arnUnderPath(arn, own.account, own.role_path))) { setCheck("idle"); return; }
    const mine = ++asked.current;
    setCheck("checking");
    const t = setTimeout(() => {
      api.checkRole(org.id, arn.trim()).then((r) => { if (asked.current === mine) setCheck(r.state === "working" ? "working" : "refused"); },
        (e) => { if (asked.current !== mine) return; setWhy(e instanceof ApiError && e.status === 400 ? e.message : null); setCheck("failed"); });
    }, 600);
    return () => clearTimeout(t);
  }, [arn, org.id, inOwn, own]);
  const idWrong = !inOwn && account.trim().length > 0 && !accountOk(account);
  const pathWrong = inOwn && arnOk(arn) && !arnUnderPath(arn, own.account, own.role_path);
  const arnWrong = arn.trim().length > 0 && (!arnOk(arn) || pathWrong);
  const tag = own ? Object.entries(own.role_tag).map(([k, v]) => `${k} = ${v}`).join(", ") : "";

  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="cloud-add-dialog" title="Add an AWS account" keep="Cancel"
      action={name.trim() ? `Add ${name.trim()}` : "Add account"} running="Adding…"
      canAct={name.trim().length > 0 && accountOk(accountTyped) && !pathWrong && check === "working" && (everyone || people.length > 0)}
      onAction={async () => {
        setRefused(null);
        try { await api.addCloudAccount(org.id, { name: name.trim(), account: accountDigits(accountTyped), role_arn: arn.trim(), everyone, ...(everyone ? {} : { people }) }); }
        catch (e) { setRefused(accountRefusal(e, accountTyped)); return false; }
        await added(name.trim());
      }}>
      <Field label="Name" hint="How people will see it when they pick an account for a project.">
        <TextInput value={name} maxLength={60} placeholder="Acme dev" onChange={(e) => setName(e.target.value)} data-testid="cloud-name" />
      </Field>
      {own && (
        <Field label="Which AWS account" group>
          <OptionCards name="which-account" value={where} onChange={(v) => { setWhere(v === "own" ? "own" : "other"); setArn(""); }}
            options={[{ value: "other", label: "Another AWS account" }, { value: "own", label: `Quark Cloud's own account (${accountTail(own.account)})` }]} />
        </Field>
      )}
      {!inOwn && (
        <Field label="AWS account ID" error={idWrong ? "An AWS account ID is 12 digits." : undefined}>
          <TextInput value={account} mono inputMode="numeric" placeholder="4418 0932 4821" invalid={idWrong} onChange={(e) => setAccount(e.target.value)} data-testid="cloud-account-id" />
        </Field>
      )}
      <div className="flex flex-col gap-2 rounded-m border border-line bg-surface-1 p-3">
        <b className="font-semibold">Create a role Quark may assume</b>
        {inOwn ? (
          <span className="text-s text-dim" data-testid="cloud-own-help">
            Create it under <span className="font-mono">{own.role_path}</span>, tag it <span className="font-mono">{tag}</span>, and give it the permissions your projects need.
            Quark adds its own guard to every session, so agents can use anything the role allows except Quark Cloud itself.
          </span>
        ) : (
          <span className="text-s text-dim">This opens AWS with a template that creates the role and trusts only {org.name} on Quark Cloud. You choose its permissions there.</span>
        )}
        {inOwn ? (
          <>
            <span className="text-s text-dim">The AWS console can't set a role's path, so create it with the AWS CLI, signed in to account {accountTail(own.account)}. Then attach its permissions in the console or with <span className="font-mono">aws iam attach-role-policy</span>.</span>
            <pre className="max-h-40 overflow-auto whitespace-pre-wrap rounded-s bg-surface-2 p-2 font-mono text-s wrap-anywhere" data-testid="cloud-own-command">{ownRoleCommand(setup.trust_policy, own)}</pre>
            <Button className="self-start" onClick={() => void copyText(ownRoleCommand(setup.trust_policy, own), "Command copied", toast)} data-testid="cloud-copy-command">Copy the command</Button>
          </>
        ) : (
        <span className="flex flex-wrap items-center gap-2">
          <ButtonLink href={setup.create_role_url} target="_blank" rel="noreferrer" data-testid="cloud-create-role">Open AWS to create the role<Icon name="open" size={12} /></ButtonLink>
          <span className="text-s text-dim">or</span>
          <Button kind="quiet" onClick={() => void copyPolicy(setup, toast)} data-testid="cloud-copy-policy">copy the trust policy</Button>
        </span>
        )}
      </div>
      <Field label="Role ARN" error={pathWrong && own ? `In Quark Cloud's own account the role must be under ${own.role_path}.` : arnWrong ? "A role ARN looks like arn:aws:iam::441809324821:role/QuarkAgents." : undefined}>
        <TextInput value={arn} mono placeholder={inOwn ? `arn:aws:iam::${own.account}:role${own.role_path}QuarkAgents` : "arn:aws:iam::441809324821:role/QuarkAgents"} invalid={arnWrong || check === "refused"} spellCheck={false} autoCapitalize="off"
          onChange={(e) => { setArn(e.target.value); setRefused(null); }} data-testid="cloud-arn" />
        <span className="min-h-5 text-s" role="status" data-testid="cloud-check">
          {check === "checking" && <Spinner label="Checking that Quark can assume this role" />}
          {check === "working" && <span className="text-green">Quark assumed this role just now. It is ready.</span>}
          {check === "refused" && <span className="text-danger-fg">AWS refused the role. Check that it exists and that its trust policy is the one above.</span>}
          {check === "failed" && <span className="text-danger-fg">{why ?? "The check didn't get an answer. Change the ARN or try again in a minute."}</span>}
        </span>
      </Field>
      <WhoMayUse everyone={everyone} setEveryone={setEveryone} people={people} setPeople={setPeople} members={members} />
      {refused && <Banner tone="danger" title="The account wasn't added.">{refused}</Banner>}
    </Dialog>
  );
}

/**
 * An account's name, who may use it and, in Quark Cloud's own account, the roles agents may pass to CloudFormation
 * and EC2 (Quark's guard refuses passing any other role there). The role itself is changed by removing and adding.
 */
function AccountSettings({ org, account, members, setup, onClose, saved }: { org: CloudOrg; account: CloudAccount; members: OrgMember[]; setup: AwsSetup | null; onClose: () => void; saved: () => Promise<void> }) {
  const [name, setName] = useState(account.name);
  const [everyone, setEveryone] = useState(account.everyone);
  const [people, setPeople] = useState<string[]>(account.people ?? []);
  const own = setup?.own_account && setup.own_account.account === account.account ? setup.own_account : null;
  const [passTyped, setPassTyped] = useState((account.pass_roles ?? []).join("\n"));
  const pass = passRolesTyped(passTyped);
  const passWrong = own ? passRolesProblem(pass, own.account, own.role_path) : null;
  const [refused, setRefused] = useState<string | null>(null);
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="cloud-settings-dialog" title={`${account.name} settings`} keep="Cancel" action="Save" running="Saving…"
      canAct={name.trim().length > 0 && (everyone || people.length > 0) && !passWrong}
      onAction={async () => {
        setRefused(null);
        try { await api.updateCloudAccount(org.id, account.id, { name: name.trim(), everyone, people: everyone ? [] : people, ...(own ? { pass_roles: pass } : {}) }); }
        catch (e) { setRefused(e instanceof Error ? e.message : String(e)); return false; }
        await saved();
      }}>
      <Field label="Name"><TextInput value={name} maxLength={60} onChange={(e) => setName(e.target.value)} data-testid="cloud-name" /></Field>
      <p className="m-0 text-s text-dim">Account {accountTail(account.account)} · role <span className="font-mono">{roleName(account.role_arn)}</span>. To use another role, remove this account and add it again.</p>
      <WhoMayUse everyone={everyone} setEveryone={setEveryone} people={people} setPeople={setPeople} members={members} />
      {own && (
        <Field label="Roles agents may pass" error={passWrong ?? undefined}
          hint={`Existing roles in this account that agents may hand to CloudFormation or EC2, such as a stack's service role or an instance role. One ARN a line, at most ${MAX_PASS_ROLES}. A passed role acts with its own permissions, so list only roles you'd let agents use directly. Quark's own roles are always refused.`}>
          <TextArea value={passTyped} mono rows={3} spellCheck={false} autoCapitalize="off" invalid={!!passWrong}
            placeholder={`arn:aws:iam::${own.account}:role/my-stack-role`} onChange={(e) => setPassTyped(e.target.value)} data-testid="cloud-pass-roles" />
        </Field>
      )}
      {refused && <Banner tone="danger" title="The settings weren't saved.">{refused}</Banner>}
    </Dialog>
  );
}

/** One line on a cloud account a person may use: "Acme dev (…4821) · through Acme Robotics, nothing to connect". */
export function myCloudAccountLine(a: MyCloudAccount): string {
  return `${a.name} (${accountTail(a.account)}) · through ${a.org_name}, ${a.state === "refused" ? "not working until an admin fixes it" : "nothing to connect"}`;
}

/** The cloud accounts a person's orgs let them use, rows for Your connections. Renders nothing where there are none. */
export function MyCloudAccounts() {
  const [mine, setMine] = useState<MyCloudAccount[]>([]);
  useEffect(() => { void api.myCloudAccounts().then(setMine, () => setMine([])); }, []);
  return (
    <>
      {mine.filter((a) => a.provider in CLOUD_NAME).map((a) => (
        <Row key={`${a.org}/${a.id}`} provider={a.provider as CloudProvider} name={CLOUD_NAME[a.provider as CloudProvider]} status={myCloudAccountLine(a)} testid="my-cloud-account">
          {a.state === "refused" ? <StatePill state="needs" label="Needs an admin" /> : <Badge>Allowed</Badge>}
        </Row>
      ))}
    </>
  );
}
