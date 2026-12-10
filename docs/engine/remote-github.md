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
  - Commits carry the App's bot as author and committer (`<slug>[bot]`, `<id>+<slug>[bot]@users.noreply.github.com`), which the control plane returns with each token. The core sets it as its git identity, and workers on nodes get it as `GIT_AUTHOR_*` and `GIT_COMMITTER_*`.
  - A Project with no GitHub token of its own uses this token. Workers on nodes get it as `GH_TOKEN`, and their clones read it through the credential file written when each clone is made.

## Setting it up

1. Configure the GitHub App (the one people sign in with) with these permissions:
   - Repository: Contents, Pull requests and Issues set to read and write; Metadata set to read.
   - Repository: Checks, Commit statuses and Actions set to read. Merging reads a PR's check runs and statuses, and a failed check's log is read through Actions. Without Checks a merge fails with `Resource not accessible by integration (HTTP 403)`.
   - Repository: Workflows set to read and write, so a worker can push a change under `.github/workflows`.
   - Organization: Members set to read. This is how the control plane checks who owns an organization.
2. Generate a private key for the App. Put `{"app_id": "<App ID>", "private_key": "<the PEM>"}` in the control stack's `GitHubAppSecret`, then run `up.sh control` again.
3. Install the App on the account or organization whose repositories the org works on.
4. In the desktop app, open **Cloud…**, then press **Link** next to the installation for that org.

## Not yet

- A worker session that outlives its token: the credential file and `GH_TOKEN` are written when the clone is made and when the worker launches, and are not refreshed during the session.
- GitHub webhooks to cores.
