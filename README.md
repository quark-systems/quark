<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/lockups/quark-lockup-on-dark.svg">
    <img alt="Quark" src="docs/brand/lockups/quark-lockup-on-light.svg" height="56">
  </picture>
</h1>

Quark is an open-source control plane for running teams of coding agents.
It starts on your own machine; a Project can later move to a Quark Cluster on Quark Cloud.
You give it a goal and the repositories it touches; a coordinator agent plans the work, hands tasks to worker agents in isolated git worktrees, and brings back pull requests that have already passed your checks.
You stay in charge: anything that needs a human (a design question, a red build, a merge) waits for you in one place.

Quark is a Rust daemon (`quarkd`) with a desktop app (Tauri + React) on top. It is MIT licensed.

## Why it exists

Running one agent in one terminal works. Running five across three repos does not: you lose track of who is doing what, questions sit unanswered in a pane you are not looking at, branches collide, and "done" means "the agent said so".
Quark is the layer that makes many agents manageable. It keeps the bookkeeping (worktrees, sessions, accounts, retries, merges) in software, and leaves the judgment to the agents and to you.

## What's good about it

- **Projects, not prompts.** The unit of work is a Project: a goal, a definition of done, its repos, its memory and its issues. One coordinator per Project owns the plan.
- **Evidence-backed pull requests.** Every task runs your repo's checks, Playwright journeys and holdout tests (which workers never see) before a PR opens. Merges rebase onto the latest main and re-verify, and a red main blocks merges until it is fixed.
- **One inbox for you.** Questions from every agent in every Project land in Decisions; PRs, checks and reviews land in the PR center. Next attention (`Ctrl/Cmd+J`) walks whatever waits on you.
- **Harness neutral.** Workers run on Claude Code, Codex, Antigravity CLI, IBM Bob, Kimi Code, Kiro, Muse, OpenCode, Pi, Rovo Dev and more, each described by a manifest rather than hard-coded. Dispatch rules route routine tasks to cheaper models and hard ones to frontier models, across several accounts.
- **Durable.** Everything is an event in a crash-safe log. Workers live in a PTY supervisor that outlives the daemon, so a crash, a reboot or a sleep resumes where it stopped.
- **Memory that is reviewable.** What a task learned becomes a proposal you accept or reject; accepted memory is a commit in the Project's own git repo.
- **Local first, cloud when you want it.** Your code, credentials and agents start on your machine, and workers can run sandboxed (Seatbelt on macOS, bubblewrap on Linux). Move a whole Project — id, issues, memories and all — to a Quark Cluster on Quark Cloud when you want it off this machine.

## Why use it

Use Quark if you already get real work out of coding agents and want more of them running at once without babysitting terminals: parallel tasks across repos, PRs you can trust, and a single place to answer questions and merge.
Quark builds itself: its own development runs as a Quark Project.

## Install

### macOS (Apple silicon)

1. Download the newest `Quark_*_aarch64.dmg` from the [releases](https://github.com/quark-systems/quark/releases) and drag Quark to Applications. The **Latest** release is the stable one; pre-releases (betas) are listed below it — get them by turning on **Get pre-releases (beta)** in the Updates screen.
2. Open Quark. Release builds are signed and notarized, so macOS opens it without a quarantine warning, and Quark updates itself from there.
3. Opening Quark starts QuarkBar, the menu bar app, which registers quarkd as a LaunchAgent and itself as a login item. The **Setup** page opens on first run and lists what this Mac still needs: git, tmux 3.2+, the [GitHub CLI](https://cli.github.com) signed in, SSH to GitHub working, [Beads](https://github.com/gastownhall/beads) (`bd` and `dolt`), and a coordinator harness signed in ([Claude Code](https://docs.claude.com/en/docs/claude-code) by default; Codex, Pi, Kiro, Antigravity CLI or IBM Bob also run a coordinator). It installs what it can with a button and gives you the command for the rest, including sign-ins.

Then click **New project**, give it a name, a goal and a repository, and pick the default agent. quarkd clones the repo and seeds the Project; the coordinator is waiting in the Project's **Agents** tab — tell it what to do.

quarkd keeps its data in `~/.quark`. Its JSON logs are in `~/.quark/logs/quarkd.<date>.jsonl`; QuarkBar's launch log is `~/Library/Logs/Quark/quarkd.log`. See the [CHANGELOG](CHANGELOG.md) for what is in each release.

### Linux and WSL

On Linux (x86_64), download `quarkd-x86_64-unknown-linux-gnu.tar.gz` from the [releases](https://github.com/quark-systems/quark/releases) and extract `quarkd`, then build the web app from source (below). In WSL (Ubuntu 24.04+, systemd on), run `install-wsl.sh` from the latest release instead:

```sh
curl -fsSL https://github.com/quark-systems/quark/releases/latest/download/install-wsl.sh | bash
```

It installs quarkd, tmux and git and runs quarkd as a systemd user service on `127.0.0.1:7380`; running it again upgrades quarkd in place.

Windows has no prebuilt app yet: use WSL for quarkd (above) and build the app from source.

## Build from source

macOS is the main target; Linux runs the daemon and the web build (the desktop build there needs the WebKitGTK packages listed in [`app/README.md`](app/README.md)). You need Rust (stable) and Node 22, plus git, tmux 3.2+, the GitHub CLI and a signed-in coordinator harness — `quarkd doctor` (below) lists anything still missing, as the app's Setup page does on Mac.

```sh
git clone git@github.com:quark-systems/quark.git   # or https://github.com/quark-systems/quark.git
cd quark
cargo run --release -p quarkd -- doctor   # what this machine still needs
cargo run --release -p quarkd
```

The daemon listens on `http://127.0.0.1:7380` and keeps its data in `~/.quark` (`QUARK_HOME` moves it). Then, in another terminal:

```sh
cd app && npm install
npm run tauri dev                         # the desktop app
# or: npm run dev, then open http://127.0.0.1:1420 in a browser
```

`--engine stub` runs an in-memory stub engine meant for tests. To try the app with no agents at all, `npm run mock` in `app/` serves demo data on the same port.

If something looks wrong, `cargo run -p quarkd -- diagnose` reports recent warnings and errors, stuck workers and decisions left waiting, read from `~/.quark` even with the daemon down. Before opening a pull request, run the checks CI runs: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`, then in `app/`: `npm ci`, `npm run build` and `npm test` (and `npm run e2e` for app changes). After a `/v1` API change, regenerate `api/openapi.json` with `cargo run -p quarkd -- openapi > api/openapi.json`. [CONTRIBUTING.md](CONTRIBUTING.md) has the full flow.

The full walkthrough, with Beads (issues and memory), optional pieces such as account quota, upgrading an older `~/.quark`, and where things live on disk, is in [Build from source](docs/getting-started/build-from-source.md).

## Documentation

[`docs/`](docs/README.md) is the documentation index: concepts, the `/v1` API, configuration files, the engine's internals (including remote hosts and Quark Clusters) and how to work on Quark itself.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Every commit is signed off under the [Developer Certificate of Origin](DCO), and everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately as in [SECURITY.md](SECURITY.md).

## License

MIT, see [LICENSE](LICENSE). Third-party notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
