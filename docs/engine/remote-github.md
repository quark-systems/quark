# GitHub on a data plane

Status: built, 2026-12-10. Code: `crates/quark-control/src/github.rs`, `crates/quarkd/src/remote_core.rs`, `crates/quarkd/src/credentials.rs`.

A data plane's agents clone, push and open pull requests with tokens from the **Quark GitHub App**. Each token belongs to one installation and lasts an hour. No one's personal token or SSH key is involved: the data plane's network closes GitHub's ssh (port 22), so git goes over https.

## Who holds what

- **The control plane** holds the App's private key. A single key can mint a token for every installation of the App, so a copy on each core would let one tenant reach another's repositories. The key never leaves the control plane.
- **An org** links one installation, and an installation serves only one org. An org admin may link:
  - an installation on their own GitHub account, matched by numeric user id;
  - an installation on a GitHub organization they own.

  Linking hands the installation's access to the org's agents, so a GitHub member who is not an owner may not link it.
- **The core** asks the control plane for a token for its org's installation (`POST /v1/data-planes/{dp}/github-token`, with its core token). The control plane mints one per call and stores none. The core does this every 30 minutes:
  - It keeps the token as `quark/core/github-token` in its own Secrets Manager path.
  - It signs `gh` in with it (`gh auth login --with-token`). `gh auth setup-git` then serves git, and `url.https://github.com/.insteadOf` rewrites `git@github.com:` remotes to https.
  - Commits are authored and committed as the Project's owner (see "Who commits" below). The App's bot is the fallback: `<slug>[bot]`, `<id>+<slug>[bot]@users.noreply.github.com`, returned by the control plane with each token and set as the core's git identity.
  - A Project with no GitHub token of its own uses this token. Workers on nodes get it as `GH_TOKEN`, and their clones read it through the credential file written when each clone is made.

## Who commits

Each Project has an accountable owner, and its agents' commits carry that person as author and committer.

- **Signing in:** a person's data-plane token carries their GitHub account (`github`: `<numeric id>:<login>`) when they signed in to Quark Cloud with GitHub.
- **Who the owner is:** whoever creates the Project. Anyone allowed to can take it over with `PUT /v1/projects/{id}/owner`; `GET` on the same path reads it. The owner is kept by issuer and subject, not by id alone, with how they were verified; an empty issuer means this Quark's own Quark Cloud and is filled in at start from the configured control plane. The owner API does not return their contact email, which is kept apart from the GitHub commit address.
- **Also runs the work:** a Quark Cloud owner who creates or takes over a Project also runs its work, so their sign-ins run it and its commits carry them. An accountable-only owner (a declared or OIDC person, or anyone filled in automatically) does not: the Project then behaves as one with no owner for sign-ins, commits and the "On behalf of" line, and a declared or OIDC owner's name never reaches an issue tracker. A change of owner sets this again for the new person. Every change is recorded in a private table (`project_owner_audit`) that nothing reads yet; the event log holds nothing about the people.
- **What commits carry:** the owner's name, and GitHub's noreply address for them (`<id>+<login>@users.noreply.github.com`), so GitHub links the commits to their account.
  - Coordinators and workers start with `GIT_AUTHOR_*` and `GIT_COMMITTER_*` set to that identity. A new owner applies from the next start.
  - A Project with no owner commits as the App's bot.
- **Off a data plane:** a Mac has no owners, and commits carry the person's own git config.



1. Configure the GitHub App (the one people sign in with) with these permissions:
   - Repository: Contents, Pull requests and Issues set to read and write; Metadata set to read.
   - Repository: Checks, Commit statuses and Actions set to read. Merging reads a PR's check runs and statuses, and a failed check's log is read through Actions. Without Checks a merge fails with `Resource not accessible by integration (HTTP 403)`.
   - Repository: Workflows set to read and write, so a worker can push a change under `.github/workflows`.
   - Organization: Members set to read. This is how the control plane checks who owns an organization.
2. Generate a private key for the App. Put `{"app_id": "<App ID>", "private_key": "<the PEM>"}` in the control stack's `GitHubAppSecret`, then run `up.sh control` again.
3. Install the App on the account or organization whose repositories the org works on.
4. In the desktop app, open **Cloud…**, then press **Link** next to the installation for that org.

## On a Quark Cluster

On a Quark Cluster (Kubernetes, `deploy/k8s`), the token stays outside the Cluster. With `QUARK_CONTROL_CLUSTERS_GITHUB_EGRESS`, the control plane gives a Cluster's core the placeholder `EGRESS_GITHUB_TOKEN` in place of a real token, and the core signs `gh` and git in with it as above. The Quark Cluster's egress gateway puts the real installation token on the core's requests to github.com and api.github.com. github-credential-provider asks the control plane for it, with the cluster token, for the actor's Cluster (atespace `dp-<id>`), and caches it until shortly before it expires. The front door never hands out installation tokens.

Org-provided agents work the same way. An org admin gives the org an Anthropic, IBM Bob or Kiro key (`PUT /v1/orgs/{org}/agents/{kind}`). The control plane passes the key to the Quark Cluster, which seals it into its users table, and keeps only the kind and the last four characters. The core learns its org's agents from `GET /v1/data-planes/{dp}/org-agents` every five minutes. For a harness whose extra accounts are keys (Bob, Kiro), it keeps a key account labelled "Provided by your org" whose key is a placeholder; the egress gateway replaces it with the org's key. Claude Code doesn't take a key account yet, so an org's Anthropic key is kept at the edge but not used.

## When a push is refused

A new task's clone on a worker host is checked before any work goes into it: `git push --dry-run` of the task branch asks GitHub for push access and changes nothing there. If GitHub refuses (401 or 403), the clone is removed and the task fails at start with a reason that names the credential the push went out with and the permission it lacks. Starting the task again checks again.

On a core Quark Cloud runs, the core asks `POST /v1/data-planes/{dp}/github-access` with `{"repo": "owner/name"}`. Quark Cloud answers with the credential (the runtime owner's GitHub sign-in through its App, or the org's linked installation), whether it can push, what is missing and how to fix it. With the App's key it checks whether the App is installed for the repository (`GET /repos/{owner}/{repo}/installation`), the installation's Contents permission, and the owner's own permission on the repository. The usual answer is that the App is not installed on the repository's owner: an owner of that account installs it and gives it the repository. On a Quark Cluster the edge replaces any token the runtime sends, so a Project's own GitHub token never reaches GitHub there; the answer says so when the Project keeps one. Elsewhere the reason names the Project's own token (with its hint) or the core's installation token.

## Not yet

- A worker session that outlives its token: the credential file and `GH_TOKEN` are written when the clone is made and when the worker launches, and are not refreshed during the session.
- GitHub webhooks to cores.
