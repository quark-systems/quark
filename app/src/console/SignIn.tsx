// Console: Access, an instance admin page (the deployment's admins only). Who may sign in to this Quark Cloud. The rule is set
// here and takes effect at once, with no redeploy (the deployment's config only seeds it). Open lets any
// GitHub account in, after a confirm; allowlist lets in the deployment admins (set in its config), the people listed
// here (kept by their numeric GitHub id, so a renamed login still works) and anyone an org has
// invited. Taking someone off ends their sign-ins and withdraws invitations waiting for them.
import { useCallback, useEffect, useState } from "react";
import { Badge, Banner, Button, Dialog, EmptyState, Field, OptionCards, PersonMark, QuarkLoader, TextInput, useToast } from "../ui";
import { api, ApiError, type AllowedPerson, type SignInMode, type SignInRule } from "./api";
import { PageHead, SectionHead, Table, Td, lastActive } from "./kit";

/** How a person is named on the list: their login when known, else their GitHub id. */
export function personName(p: Pick<AllowedPerson, "login" | "github_id">): string {
  return p.login ? `@${p.login}` : `GitHub user ${p.github_id}`;
}

/** Why a person is on the list, in a few words. */
export function viaLine(p: Pick<AllowedPerson, "via" | "added_by">): string {
  return p.via === "invitation" ? "Invited to an org" : p.added_by ? `Added by ${p.added_by}` : "Added by an admin";
}

/** The two rules, as the Access page offers them. */
export const RULES: { value: SignInMode; label: string; description: string }[] = [
  { value: "allowlist", label: "Only people on the list", description: "Anyone else who signs in with GitHub is told this Quark Cloud is invite-only." },
  { value: "open", label: "Anyone with a GitHub account", description: "Anyone who signs in with GitHub gets in and can create an org. You confirm before this takes effect." },
];

export function SignIn() {
  const toast = useToast();
  const [rule, setRule] = useState<SignInRule | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [login, setLogin] = useState("");
  const [removing, setRemoving] = useState<AllowedPerson | null>(null);
  const [opening, setOpening] = useState(false);
  const load = useCallback(async () => {
    try { setRule(await api.signIn()); setErr(null); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  }, []);
  useEffect(() => { void load(); }, [load]);

  if (!rule) {
    return err ? <Banner tone="danger" title="Sign-in didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading sign-in" /></div>;
  }

  const setMode = async (mode: SignInMode) => {
    try {
      await api.setSignInRule(mode);
      await load();
      toast(mode === "open" ? "Anyone with a GitHub account can sign in" : "Only people on the list can sign in");
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  };
  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="sign-in">
      <PageHead title="Access" sub="Who may sign in to this Quark Cloud at all. Orgs then decide who joins them."
        action={<Button kind="primary" onClick={() => { setLogin(""); setAdding(true); }} data-testid="sign-in-add-open">Allow people</Button>} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}

      <section className="flex max-w-[760px] flex-col gap-2.5" data-testid="sign-in-rule">
        <SectionHead>Rule</SectionHead>
        <OptionCards name="sign-in-rule" value={rule.mode} options={RULES}
          onChange={(m) => { if (m === "open") setOpening(true); else void setMode(m); }} />
        <p className="m-0 text-s text-dim">
          Takes effect at once for new sign-ins. {rule.mode === "open"
            ? "While anyone may sign in, the list below has no effect."
            : "People already signed in keep their access until you remove them from the list."}
        </p>
      </section>

      <section className="flex flex-col gap-2.5">
        <SectionHead count={rule.people.length}>Allowed people</SectionHead>
        <Table label="People who may sign in" testid="sign-in-people"
          head={[{ label: "Person" }, { label: "Why" }, { label: "Since" }, { label: "Actions", hidden: true }]}
          empty={rule.people.length === 0 ? <EmptyState title="Nobody added yet" action={<Button onClick={() => { setLogin(""); setAdding(true); }}>Add people</Button>}>
            People you add, and people who join an org from an invitation, show here.</EmptyState> : undefined}>
          {rule.people.map((p) => (
            <tr key={p.github_id} data-testid="sign-in-person">
              <Td grow>
                <span className="flex min-w-0 items-center gap-2.5">
                  <PersonMark name={p.login ?? p.github_id} login={p.login} />
                  <span className="truncate font-semibold">{personName(p)}</span>
                </span>
              </Td>
              <Td className="text-dim">{viaLine(p)}</Td>
              <Td className="text-dim">{lastActive(p.added_at)}</Td>
              <Td right>
                <Button kind="quiet" className="h-7 px-2 text-s" onClick={() => setRemoving(p)} data-testid="sign-in-remove" aria-label={`Remove ${personName(p)}`}>Remove</Button>
              </Td>
            </tr>
          ))}
        </Table>
      </section>

      <section className="flex flex-col gap-2.5">
        <SectionHead count={rule.admins.length} note="Set in the deployment's config">Deployment admins</SectionHead>
        <div className="flex flex-wrap gap-2" data-testid="sign-in-admins">
          {rule.admins.length ? rule.admins.map((id) => <Badge key={id}>GitHub user {id}</Badge>) : <span className="text-s text-dim">None</span>}
        </div>
        <p className="m-0 text-s text-dim">Deployment admins can always sign in and manage this page.</p>
      </section>

      <Dialog open={adding} onOpenChange={setAdding} form title="Let someone sign in" testid="sign-in-add"
        keep="Cancel" action="Add" running="Adding…" canAct={login.trim().replace(/^@/, "").length > 0}
        onAction={async () => {
          try {
            const r = await api.allowSignIn(login.trim());
            await load();
            toast(`@${r.login} can sign in`);
          } catch (e) {
            if (e instanceof ApiError && e.code === "no_such_login") throw new Error(`GitHub has no person called ${login.trim()}.`);
            throw e;
          }
        }}>
        <Field label="GitHub login" hint="Kept by their GitHub id, so it still works if they rename their account.">
          <TextInput value={login} maxLength={40} placeholder="octocat" autoFocus onChange={(e) => setLogin(e.target.value)} data-testid="sign-in-login" />
        </Field>
      </Dialog>

      <Dialog open={opening} onOpenChange={setOpening} danger testid="sign-in-open-dialog"
        title="Let anyone with a GitHub account sign in?" keep="Keep the list" action="Let anyone in" running="Changing…"
        consequences={["Anyone who signs in with GitHub gets an account and can create an org.", "The list stays, and is used again if you switch back.", "Orgs still decide who joins them."]}
        onAction={async () => {
          await api.setSignInRule("open");
          await load();
          toast("Anyone with a GitHub account can sign in");
        }} />

      <Dialog open={!!removing} onOpenChange={() => setRemoving(null)} danger testid="sign-in-remove-dialog"
        title={removing ? `Stop ${personName(removing)} signing in?` : ""} keep="Keep" action="Remove" running="Removing…"
        consequences={["They are signed out everywhere within 15 minutes, and can't sign in again.", "Invitations waiting for them are withdrawn.", "Their orgs, projects and runtimes stay as they are."]}
        onAction={async () => {
          if (!removing) return;
          await api.disallowSignIn(removing.github_id);
          await load();
          toast(`${personName(removing)} can no longer sign in`);
        }} />
    </div>
  );
}
