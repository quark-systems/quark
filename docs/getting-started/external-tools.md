# External tools

Every program outside this repository that quarkd, the desktop app or the menu bar app runs at runtime. Rust and npm library dependencies are not listed; see `Cargo.lock`, `app/package.json` and [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md).
Keep this page current: a PR that makes Quark shell out to a new program, or stop using one, updates it, and adds a check to `crates/quarkd/src/setup.rs` (`quarkd doctor`, `GET /v1/setup`) when people must install it.

## Third-party helper tools

Small tools Quark inherited from firstmate. Each one is a candidate to port into Quark, as the native worktree pool did for treehouse and the native quota readers did for quota-axi.

| Tool | What Quark uses it for | Where | How it is installed | Required |
| :--- | :--- | :--- | :--- | :--- |
| `treehouse` 3.1.2+ ([kunchenguid/treehouse](https://github.com/kunchenguid/treehouse)) | Only as a fallback: quarkd's own native pool serves worktrees by default, on treehouse's pool format. `QUARK_WORKTREE_POOL=treehouse` uses treehouse instead (e.g. for a jj repository, the one setting the native pool refuses), and `QUARK_WORKTREE_POOL=shadow` runs it with the native pool compared | `crates/quark-worktree/src/treehouse.rs`, `crates/quarkd/src/native_worktrees.rs` | `selfhost/treehouse.sh` (pinned sha256); CI downloads it for the parity tests (`TREEHOUSE_BIN`) | No: only with `QUARK_WORKTREE_POOL=treehouse` or `shadow` |

Account quota for every harness with a quota reader (Claude Code, Codex, IBM Bob, Kiro CLI, Grok, Kimi Code, Cursor, Antigravity, Muse, Gemini CLI, GitHub Copilot, OpenRouter, DeepSeek, Z.ai, MiniMax, OpenCode Go, Command Code, Xiaomi MiMo and Alibaba Coding Plan, and every provider Pi and OpenCode are signed in to) is read by quarkd itself (`crates/quark-dispatch/src/local/`). `quota-axi` and `tasks-axi`, needed in the firstmate era, are no longer used.

## Core tools

| Tool | What Quark uses it for | Where | How it is installed | Required |
| :--- | :--- | :--- | :--- | :--- |
| `git` 2.34+ | Repos, worktrees, branches, rebases and merges, Project memory. Trial merges (conflict lists, squash-merge detection) use `git merge-tree --write-tree` on 2.38+, and on older versions the same three-way merge in a throwaway index with `git merge-file` for the content; a git that cannot answer counts as not landed | `crates/quark-worktree`, `crates/quark-verify`, `crates/quarkd` (`project_repo.rs`, `worktree.rs`, `gates.rs`, `memory.rs`) | System or Homebrew | Yes |
| `git-lfs` ([Git LFS](https://git-lfs.com)) | The library keeps images, binary files and files over 5 MB through LFS in each Project repo (`git lfs install --local` in the checkout, objects in the bare repo's `lfs/objects`), so every version stays in history | `crates/quarkd/src/project_repo.rs`, `crates/quarkd/src/artifacts.rs` | `brew install git-lfs` | No: without it those files go into git as they are |
| `tmux` 3.2+ | Coordinator terminals, over one shared server in control mode | `crates/quark-sessions/src/tmux/`, `crates/quark-runtime/src/tmux.rs` | `brew install tmux`; `--tmux` or `QUARKD_TMUX` picks the binary | Yes |
| `gh` (GitHub CLI) | [Never waits on a locked keyring](#gh-on-a-linux-machine-nobody-signs-in-to). The PR center and merges (`gh api`), cloning, the GitHub token for Beads sync (`gh auth token` when `GITHUB_TOKEN` is unset), and GitHub Copilot's quota when no other Copilot sign-in is found | `crates/quark-gh` (every call goes through it), `crates/quarkd/src/forge.rs`, `crates/quark-verify/src/forge.rs`, `crates/quarkd/src/beads.rs`, `crates/quark-dispatch/src/local/copilot.rs` | `brew install gh`, then `gh auth login` | Yes |
| `bd` ([Beads](https://beads.gascity.com)) | The Issues tab, decisions and Beads memory; `quarkd triage` files issues with it | `crates/quarkd/src/beads.rs`, `crates/quarkd/src/beads/`, `crates/quarkd/src/triage.rs` | Latest bd from beads.gascity.com; `QUARKD_BD` picks the binary | Yes (Setup requires it for 0.1) |
| `dolt` | The SQL server Beads runs each Project's database on (server mode) | `crates/quarkd/src/beads.rs` (checked before Beads starts) | [Dolt install](https://docs.dolthub.com/introduction/installation), e.g. `brew install dolt`; `BEADS_DOLT_BIN` overrides | With `bd` |
| `curl` | The providers' usage APIs (Claude Code, Codex, IBM Bob, Grok, Kimi Code, Cursor, Muse, Gemini CLI, GitHub Copilot and the key-based providers), and the dispatch classifier's HTTP calls (System One or Ollama); the key goes on stdin, never argv | `crates/quark-dispatch/src/local/`, `crates/quark-dispatch/src/classify.rs` | System | For quota and the classifier |
| `bl` (Alibaba Cloud CLI) | Alibaba Coding Plan's quota (`bl usage token-plan --output json`) | `crates/quark-dispatch/src/local/alibaba.rs` | Alibaba Cloud's installer, then `bl login` | For Alibaba quota only |
| `tailscale` | The address `quarkd pair` tells a new device, when `--hosted-address` is not set (`tailscale status --json`, `tailscale serve status --json`) | `crates/quarkd/src/pairing.rs` | [Tailscale](https://tailscale.com/download) | No: without it the code comes without an address |
| `ssh` | Remote runtimes for SSH hosts | `crates/quark-runtime/src/exec.rs`, `crates/quark-runtime/src/ssh.rs` | System OpenSSH; `QUARK_SSH` overrides | For SSH hosts only |
| `bash`, `sh` | Verification gate checks, trigger commands, login-shell PATH and quoting probes | `crates/quark-verify/src/pipeline.rs`, `crates/quark-triggers/src/commands.rs`, `crates/quark-runtime/src/quote.rs`, `app/src-tauri/src/release.rs` | System | Yes |

## gh on a Linux machine nobody signs in to

`gh` keeps its login in the system keyring when there is one. A desktop unlocks its keyring when you sign in to it; over SSH, or after an unattended restart, it stays locked. `gh` then asks for a password on a screen nobody looks at, and hangs. Quark never lets it wait for that prompt, and never unlocks a keyring itself.

**Sign in without the keyring**, on the machine Quark runs on and as the same user:

```sh
DBUS_SESSION_BUS_ADDRESS=disabled: gh auth login --insecure-storage
```

The token then goes to `~/.config/gh/hosts.yml`, which only that user can read. Setting `GH_TOKEN` in quarkd's environment works too. Setup and `quarkd doctor` say when this is needed.

Before each `gh`, Quark looks at the keyring `gh` would use, which never shows a prompt:

| The keyring | What `gh` does |
| :--- | :--- |
| unlocked | runs as it does for you, with the login in the keyring |
| locked | runs without the session bus, with `GH_TOKEN` or the login in its own file |
| not there, or silent for 5 seconds (2 for a worker's `gh`) | the same |

When neither has a login, the error says that it may be in the keyring, and how to sign in without it. A keyring that locks is noticed at the next call, one that you unlock within 30 seconds, and at once in Setup. quarkd's own calls each have a time limit (10 to 60 seconds), after which `gh` and what it started are stopped.

When GitHub rate-limits the account, quarkd's `gh` calls share one hold per allowance (REST and GraphQL are kept apart) until GitHub's reset time — learned from the response headers of one `gh api -i` request, since `gh`'s error text holds no reset time and `gh api rate_limit` is not trusted — capped at one hour. Background calls answer at once with "GitHub is limiting requests" instead of running `gh` again, clicks go first, and background merges pause while a hold is on. Pull requests whose `updatedAt` has not moved are not re-read for comments (checks and reviews still are), and a merge reads the pull request and its checks fresh first: if its state cannot be read, the merge waits.

Workers, coordinators, rules and git get the same through a small `gh` in `~/.quark/shims`, first on their `PATH` (on a worker host, `quark-relay` puts it there). Only `gh` loses the session bus, not the agent. If `gh auth setup-git` made `gh` git's credential helper, git started by Quark uses the wrapper as well (git 2.31 or later; restart Quark after running it), and your git config is not changed. The wrapper reads git's credential helpers for the repository git will really use — honouring `git -C`, `--git-dir`, `--work-tree`, `-c` and `GIT_DIR` — so a repository's own helpers are kept. If quarkd or `quark-relay` cannot run (missing, not executable, or replaced mid-rebuild), the scripts fall back to the real `gh` and `git` on `PATH`, with `gh` still off the session bus. The wrapper sets no time limit, because commands such as `gh run watch` are meant to run long. It is not used by a command that names `gh` by its full path, or by a login shell other than bash that sets `PATH` anew.

On macOS nothing changes: `gh` runs as it is.

## Agent harnesses

The coordinator and workers are CLI agents. Each has a manifest in `crates/quark-harness/manifests/`, which names the binary quarkd detects on `PATH` and the install hint the app shows. You need at least one coordinator harness: Claude Code (the default, and the default worker), Codex, Pi, IBM Bob, Kiro CLI or the Antigravity CLI. For Google's models, use the Antigravity CLI (`agy`), Google's current CLI; Gemini CLI still works as a worker.

| Harness | Binary | Install |
| :--- | :--- | :--- |
| Claude Code | `claude` | `npm install -g @anthropic-ai/claude-code` |
| Codex | `codex` | `npm install -g @openai/codex` |
| Cursor Agent | `cursor-agent` or `agent` | `curl https://cursor.com/install -fsS \| bash` |
| Gemini CLI | `gemini` | `npm install -g @google/gemini-cli` |
| OpenCode | `opencode` | `npm install -g opencode-ai` |
| Pi, Pi (signed) | `pi`, `pi-signed` | `npm install -g @mariozechner/pi-coding-agent` |
| IBM Bob | `bob` | Vendor installer |
| Kiro CLI | `kiro-cli` | Vendor installer |
| Antigravity CLI | `agy` | Vendor installer |
| Grok Build | `grok` | Vendor installer |
| Kimi Code | `kimi` | Vendor installer |
| Muse Code | `muse` | Vendor installer |
| Oh My Pi | `omp` | Vendor installer |
| Rovo Dev | `rovo` | Vendor installer |

OpenCode workers are checked with OpenCode 2.6.7. Quark starts them as `opencode mini --standalone --model <model> --session <id> --prompt=<brief>`: OpenCode's minimal interactive interface, with a private server for each worker rather than your background service. Your OpenCode config and logins apply and are not changed; for that launch only, Quark adds its own tools and a plugin that says when a turn starts and ends ([how](../engine/supervision.md#opencode)). Your permission rules apply too: Quark allows its own tools, and neither overrides a rule for anything else nor opens `.env` files to workers. By default OpenCode asks before it reads a `.env` file. Quark notices that prompt through its plugin and asks you in the app, with the same choices OpenCode offers; your answer goes back through the plugin. If the plugin did not load, the prompt stays in the worker's terminal, as before. Older versions have not been checked; one without `opencode mini` or these flags exits as soon as it starts. Compare `opencode --version`, and update with `opencode upgrade`.

The Transcript view reads an OpenCode worker's conversation from OpenCode's own database (`~/.local/share/opencode/opencode.db`, or where `XDG_DATA_HOME` or `OPENCODE_DB` puts it), read-only. That database holds your own sessions too: Quark reads only the session it named when it started the worker. OpenCode does not document the database's tables, so a new version can change them. The Transcript view then says the transcript is not available, and the worker and its terminal carry on.

A manifest's `models.list` command, if any, also runs to list models (`crates/quark-harness/src/catalog.rs`).

Some quota readers also run a harness's own CLI (`crates/quark-dispatch/src/local/`): `agy -p /quota --output-format json` for Antigravity's quota (with stand-in `open` and `xdg-open` first on its `PATH`, so it never opens a browser), `grok models` to let the Grok CLI renew a rejected session, and `claude doctor` to let Claude Code renew an expired one. Gemini CLI is not run; its OAuth client is read from its installed `oauth2.js` to renew an expired token in memory.

## Operating system tools

Shipped with the OS; listed so a port to a new platform knows what to replace.

| Tool | What Quark uses it for | Where | Platform |
| :--- | :--- | :--- | :--- |
| `security` | Keychain (Linux needs no tool: Quark keeps secrets in the [system keyring or a sealed file](../engine/credentials.md#on-linux)): whether a harness login exists, the Claude Code, Cursor CLI, Muse and Copilot CLI logins for their quota reads, API keys for key accounts and default logins (Bob, Kiro), the classifier's `keychain:` credential | `crates/quark-harness/src/host.rs`, `crates/quarkd/src/secrets.rs`, `crates/quark-dispatch/src/classify.rs`, `crates/quark-dispatch/src/local/` (`claude.rs`, `support.rs`) | macOS |
| `sqlite3` | Cursor's sign-in from the editor's `state.vscdb`, for its quota read (opened read-only) | `crates/quark-dispatch/src/local/cursor.rs` | macOS (Linux: `apt install sqlite3`) |
| `sandbox-exec` | Seatbelt isolation for sandboxed workers | `crates/quark-isolation/src/seatbelt.rs` | macOS |
| `bwrap` (bubblewrap) | Sandbox isolation for workers, when installed | `crates/quark-isolation/src/bwrap.rs` | Linux (`apt install bubblewrap`) |
| `sysctl` | Memory pressure for host health | `crates/quark-hosts/src/pressure.rs` | macOS (Linux reads `/proc/pressure`) |
| `ps` | Which process is in a terminal's foreground | `crates/quark-sessions/src/tmux/mod.rs` | macOS, Linux |
| `hostname` | The host name in `quarkd diagnose` reports | `crates/quarkd/src/diagnose.rs` | macOS, Linux |
| `launchctl` | The menu bar app restarts quarkd's launch agent | `mac/Sources/QuarkMenuBar/Daemon.swift` | macOS |

## Services

Reached over the network rather than run as a program.

| Service | What for | Where |
| :--- | :--- | :--- |
| GitHub API | PRs, checks, merges (through `gh`), Beads sync to `refs/dolt/data` | `crates/quarkd/src/forge.rs`, `crates/quarkd/src/beads.rs` |
| Anthropic OAuth usage API (`api.anthropic.com/api/oauth/usage`) | Claude Code's session and weekly windows, with Claude Code's own login | `crates/quark-dispatch/src/local/claude.rs` |
| ChatGPT usage API (`chatgpt.com/backend-api/wham/usage`) | Codex's session and weekly windows, with Codex's (or Pi's) login | `crates/quark-dispatch/src/local/codex.rs` |
| IBM Bob usage API | Bob's live coin usage; needs `BOB_API_KEY` (or the older `BOBSHELL_API_KEY`) in quarkd's environment | `crates/quark-dispatch/src/local/bob.rs` |
| System One API or an Ollama server | The dispatch classifier, when configured in `~/.quark/config.yaml` | `crates/quark-dispatch/src/classify.rs` |
