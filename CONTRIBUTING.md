# Contributing to Quark

Thanks for helping. This page covers how to get Quark building, how a change gets from your branch into `main`, and the one agreement every contribution carries: the Developer Certificate of Origin.

By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately as described in [SECURITY.md](SECURITY.md), never in a public issue.

## Ways to contribute

- **Report a bug or ask for a feature** with the [issue forms](https://github.com/quark-systems/quark/issues/new/choose). Search first; add to an existing issue rather than opening a second one.
- **Fix something.** Small fixes (a typo, a clear bug) can go straight to a pull request. For a new feature, a new API route or anything that changes how Quark works, open an issue first so we can agree on the approach before you build it.
- **Improve the docs** in [`docs/`](docs/README.md).

## Build and test

Set up the tools and build from source as in [Build from source](docs/getting-started/build-from-source.md). You need Rust (stable) and Node 22. [Working on Quark](docs/development/README.md) explains the repository layout and the crates.

Before you open a pull request, run the same checks CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd app
npm ci
npm run build           # typecheck and production bundle
npm test                # unit tests (vitest)
npm run e2e             # Playwright against the demo daemon
```

- Dev and test builds use small debug information by default (see [Build sizes](docs/development/README.md#build-sizes)); do not add `CARGO_PROFILE_*_DEBUG` or `CARGO_INCREMENTAL` settings to scripts or CI to work around build size — set them only for a one-off debugger session as documented there.
- After changing the `/v1` API, regenerate the contract with `cargo run -p quarkd -- openapi > api/openapi.json` and commit it. CI checks the API stays compatible with the last release.
- For a change you can see in the app, prove it in the running product, not only in tests: the `verify-quark` agent skill (`.agents/skills/verify-quark`) launches an isolated quarkd and app and drives them.

## Making a change

1. Fork the repository (or, with write access, create a branch) and branch from the latest `main`.
2. Keep a pull request to one change. Add or update tests with it, and update the docs and [`CHANGELOG.md`](CHANGELOG.md) when the change is visible to users.
3. **Rebase onto `main`** before you ask for review and again before merge (`git fetch origin && git rebase --signoff origin/main`). Don't merge `main` into your branch.
4. Open the pull request and fill in the template. CI must be green: the Rust and desktop app jobs, and the DCO check.
5. A maintainer reviews it. Pull requests are squash-merged, so the PR title becomes the commit on `main`.

### Commit messages and PR titles

Write the subject as a plain sentence about what changes for the person using Quark, not about the code: "Update banner in the cloud says the update is this computer's", not "fix: banner logic". In the body, say what was wrong and what the change does. Every commit ends with its `Signed-off-by` line, below.

## Sign off your commits (DCO)

Quark uses the [Developer Certificate of Origin](DCO) (DCO) 1.1 instead of a contributor license agreement. By signing off a commit you certify that you wrote it, or otherwise have the right to submit it under the project's MIT license, as the DCO's four points set out. You keep the copyright to your contribution; it is licensed to everyone under the [MIT License](LICENSE).

Every commit in a pull request needs a sign-off line whose email matches the commit's author:

```
Signed-off-by: Ada Lovelace <ada@example.com>
```

Git adds it for you with `-s`:

```sh
git commit -s -m "Decisions show the agent that asked"
```

The `DCO` check on each pull request (`.github/workflows/dco.yml`, running `scripts/dco-check.sh`) fails on a commit without one. To fix a branch, add sign-offs to every commit and force-push:

```sh
git rebase --signoff origin/main
git push --force-with-lease
```

Use your real name, or the name you are known by in the community; no anonymous contributions. Commits from GitHub's web editor need sign-off too (the repository requires it). Bot accounts (`*[bot]`) are exempt.

### Coding agents

Changes written with a coding agent are welcome, and Quark builds itself with them. The person who directs the agent and opens the pull request is the contributor and takes responsibility for its commits under the DCO, exactly as for code they typed. Agents working in this repository are told to commit with `-s` in [`AGENTS.md`](AGENTS.md), so each commit is signed off by whichever identity authored it. Co-author trailers (`Co-authored-by:`) for an agent are fine alongside the sign-off.

## Repository rules

[`AGENTS.md`](AGENTS.md) holds the rules every change follows, whether a person or an agent writes it. The main ones:

- **App words** follow [app/GLOSSARY.md](app/GLOSSARY.md): one name per concept, and its copy rules.
- **App screens** are built from the shared parts in `app/src/ui`. A new shared part gets an entry in the component catalogue (`app/src/ui/catalogue.tsx`) in the same pull request. New CSS uses the tokens at the top of `app/src/styles.css`, never raw hex.
- **Long text and contrast.** Text you don't control follows the long text rules in [docs/design-system/README.md](docs/design-system/README.md) (names truncate, previews clamp, answers wrap). Never dim text with opacity or alpha; use the text tokens. `app/e2e/longText.spec.ts` checks every screen; add a screen there when you add one.
- **Design system.** `docs/design-system/` is vendored from the Quark Systems design system and is not edited here. A change to tokens or reference components is made at the source and then copied over, as [VENDORED.md](docs/design-system/VENDORED.md) describes. Mention it in your pull request and a maintainer will make the source change.
- **Third-party code** keeps its license notice. Only add code under a license compatible with MIT, and record it in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Issues and planning

Public bugs and feature requests live in [GitHub issues](https://github.com/quark-systems/quark/issues). The maintainers also plan work with [Beads](https://github.com/gastownhall/beads) (`bd`), which Quark itself uses for Project issues; you don't need it to contribute.

## License

Quark is licensed under the [MIT License](LICENSE). Contributions are accepted under the same license, certified by the DCO sign-off above.
