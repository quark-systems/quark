// Console: Connections (admins and owners). The outside services agents in the org may reach.
// Source control is GitHub, through the Quark GitHub App installed on the team's GitHub account:
// projects get hour-long tokens from it and nobody pastes one. GitHub Issues comes with it.
import React, { useCallback, useEffect, useState } from "react";
import { Badge, Banner, Button, ButtonLink, Dialog, IconButton, Icon, Menu, QuarkLoader, StatePill, useToast } from "../ui";
import { api, type CloudOrg, type OrgGitHub } from "./api";
import { PageHead, SectionHead } from "./kit";
import { OrgTrackers } from "./Trackers";
import { OrgCloudAccounts } from "./CloudAccounts";
import { OrgSecretPolicy } from "./Secrets";

/** GitHub's mark (Octicons, MIT). */
export function GitHubMark({ size = 22 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <path d="M8 0c4.42 0 8 3.58 8 8a8.013 8.013 0 0 1-5.45 7.59c-.4.08-.55-.17-.55-.38 0-.27.01-1.13.01-2.2 0-.75-.25-1.23-.54-1.48 1.78-.2 3.65-.88 3.65-3.95 0-.88-.31-1.59-.82-2.15.08-.2.36-1.02-.08-2.12 0 0-.67-.22-2.2.82-.64-.18-1.32-.27-2-.27-.68 0-1.36.09-2 .27-1.53-1.03-2.2-.82-2.2-.82-.44 1.1-.16 1.92-.08 2.12-.51.56-.82 1.28-.82 2.15 0 3.06 1.86 3.75 3.64 3.95-.23.2-.44.55-.51 1.07-.46.21-1.61.55-2.33-.66-.15-.24-.6-.83-1.23-.82-.67.01-.27.38.01.53.34.19.73.9.82 1.13.16.45.68 1.31 2.69.94 0 .67.01 1.3.01 1.49 0 .21-.15.45-.55.38A7.995 7.995 0 0 1 0 8c0-4.42 3.58-8 8-8Z" />
    </svg>
  );
}

/** What is known about the org's GitHub connection, in one line: "Organization acme-robotics · 12 repositories · installed by Dana Okafor on Dec 12". */
export function githubLine(gh: OrgGitHub): string {
  const i = gh.installation;
  if (!i) return "";
  const day = i.installed_at ? new Date(i.installed_at).toLocaleDateString(undefined, { month: "short", day: "numeric" }) : null;
  return [
    `${(i.account_kind ?? i.kind)?.toLowerCase() === "user" ? "Account" : "Organization"} ${i.account}`,
    typeof i.repositories === "number" ? `${i.repositories} ${i.repositories === 1 ? "repository" : "repositories"}` : null,
    i.installed_by ? `installed by ${i.installed_by.name}${day ? ` on ${day}` : ""}` : null,
  ].filter(Boolean).join(" · ");
}

/** One service as a row: its mark, its name, one line, and what can be done with it. */
function ServiceRow({ mark, name, status, children, testid }: { mark: React.ReactNode; name: string; status: React.ReactNode; children?: React.ReactNode; testid?: string }) {
  return (
    <div data-testid={testid} className="flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5">
      <span className="grid size-7 flex-none place-items-center">{mark}</span>
      <div className="flex min-w-[200px] flex-1 flex-col">
        <span className="truncate font-semibold">{name}</span>
        <span className="text-s text-dim wrap-anywhere">{status}</span>
      </div>
      <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">{children}</div>
    </div>
  );
}

const box = "rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line";

export function Connections({ org }: { org: CloudOrg }) {
  const toast = useToast();
  const [gh, setGh] = useState<OrgGitHub | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [unlinking, setUnlinking] = useState(false);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
  const load = useCallback(async () => {
    try { setGh(await api.github(org.id)); setErr(null); } catch (e) { fail(e); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);
  // Installing the App happens on GitHub in another tab: look again when this one is back in front.
  useEffect(() => {
    const again = () => { if (document.visibilityState === "visible") void load(); };
    document.addEventListener("visibilitychange", again);
    return () => document.removeEventListener("visibilitychange", again);
  }, [load]);

  if (!gh) {
    return err ? <Banner tone="danger" title="Connections didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading connections" /></div>;
  }

  const linked = gh.installation;
  const linkable = gh.linkable.filter((i) => i.id !== linked?.id);
  const link = async (id: number, account: string) => {
    setBusy(true);
    try { await api.linkGitHub(org.id, id); await load(); toast(`GitHub is connected to ${account}`); } catch (e) { fail(e); } finally { setBusy(false); }
  };

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="connections">
      <PageHead title="Connections" sub={`The outside services agents in ${org.name} may reach.`} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}

      <section className="flex flex-col gap-2.5" aria-labelledby="conn-source">
        <SectionHead id="conn-source" note="Where projects clone, push and open pull requests.">Source control</SectionHead>
        <div className={box}>
          <ServiceRow testid="github-link" mark={<GitHubMark />} name="GitHub"
            status={!gh.ready ? "This Quark Cloud has no GitHub App yet. Whoever runs it sets one up first."
              : linked ? githubLine(gh)
              : linkable.length ? "Not connected. The Quark GitHub App is installed; choose the account to use."
              : "Not connected. Agents can't reach the org's repositories until the Quark GitHub App is installed."}>
            {gh.ready && linked && (
              <>
                <StatePill state="done" label="Connected" />
                {(linked?.manage_url ?? gh.install_url) && <ButtonLink href={(linked?.manage_url ?? gh.install_url)!} target="_blank" rel="noreferrer" data-testid="github-repos">Choose repositories<Icon name="open" size={12} /></ButtonLink>}
                <Menu label="More for GitHub" align="end" groups={[
                  ...(linkable.length ? [{ label: "Use another account", actions: linkable.map((i) => ({ label: i.account, onSelect: () => void link(i.id, i.account) })) }] : []),
                  { actions: [{ label: "Disconnect GitHub…", danger: true, testid: "github-unlink", onSelect: () => setTimeout(() => setUnlinking(true), 0) }] },
                ]} trigger={<IconButton label="More for GitHub" data-testid="github-more"><Icon name="more" size={16} /></IconButton>} />
              </>
            )}
            {gh.ready && !linked && (
              <>
                <StatePill state="needs" label="Not connected" />
                {linkable.map((i) => <Button key={i.id} kind="primary" disabled={busy} onClick={() => void link(i.id, i.account)} data-testid="github-use">Use {i.account}</Button>)}
                {gh.install_url && <ButtonLink kind={linkable.length ? "secondary" : "primary"} href={gh.install_url} target="_blank" rel="noreferrer" data-testid="github-install">{linkable.length ? "Install on another account" : "Connect GitHub"}<Icon name="open" size={12} /></ButtonLink>}
              </>
            )}
          </ServiceRow>
        </div>
        {gh.ready && !linked && linkable.length === 0 && <p className="m-0 text-s text-dim">Connect GitHub opens GitHub in a new tab. Install the Quark App on the account or organization that holds your repositories, then come back here.</p>}
      </section>

      <section className="flex flex-col gap-2.5" aria-labelledby="conn-trackers">
        <SectionHead id="conn-trackers" note="Each project picks one in its own settings.">Issue trackers</SectionHead>
        <div className={box}>
          <ServiceRow testid="github-issues" mark={<GitHubMark />} name="GitHub Issues"
            status={linked ? "Comes with GitHub. Nothing else to connect." : "Comes with GitHub. Connect GitHub above to use it."}>
            <Badge>{linked ? "Always on" : "Needs GitHub"}</Badge>
          </ServiceRow>
          <OrgTrackers org={org} />
        </div>
      </section>

      <OrgCloudAccounts org={org} />

      <OrgSecretPolicy org={org} />

      <Dialog open={unlinking} onOpenChange={setUnlinking} danger testid="github-disconnect"
        title={`Disconnect GitHub from ${org.name}?`} keep="Keep GitHub connected" action="Disconnect GitHub" running="Disconnecting…"
        consequences={[`Agents in every project lose access to ${linked?.account ?? "the org"}'s repositories within the hour.`, "Work that is running can no longer push or open pull requests.", "The Quark App stays installed on GitHub. Connecting again restores access."]}
        onAction={async () => { await api.unlinkGitHub(org.id); await load(); toast("GitHub is disconnected"); }}>
        Projects in {org.name} use this connection to clone, push and open pull requests.
      </Dialog>
    </div>
  );
}
