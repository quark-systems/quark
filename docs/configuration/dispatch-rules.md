# Dispatch rules

Dispatch rules (ADR-11, `crates/quarkd/src/crew_dispatch.rs`) decide which harness, model and account run each task.
They live in the Project repo's `dispatch.yaml`, and the app's Settings › Dispatch edits them. The [Dispatch API](../api/dispatch.md) reads, saves and tests them.

## Default rules

The default rules are a template, kept in `~/.quark/dispatch.yaml` and edited in the app menu under Projects › Dispatch.
A new Project gets its own copy in its `dispatch.yaml` when it is created, with candidates filled from the agents set up then:
a rule keeps the candidates you saved whose agent is available, and a rule (or the default) left with none gets one candidate per available agent, the Project's own agent first, picked for its tier.
Claude Code and Kiro get Haiku for Trivial, Sonnet for Standard and the default, and Opus for Complex and Scout; any other harness runs its own default model, at low effort for Trivial, medium for Standard and high for Complex and Scout where it takes efforts.
An agent is available when its harness is installed and it has an enabled, signed-in account. A Project cannot be created without one (`409 no_agent`).

Projects made before this, whose `dispatch.yaml` lists no `rules` or `default` of their own, follow the default rules, filled the same way each time they are read. Reset to defaults puts a Project back on that footing (in a commit, so its rules stay in the history).

A Project's `classifier` block is its own either way.

Until default rules are saved, Quark ships recommended tiers with no candidates: Trivial, Standard, Complex and Scout, and a default for any other task.

## OpenCode effort is a model variant

An OpenCode worker's `effort` is the model's variant, not a separate flag: Quark starts it with `--model provider/model#effort` (for example `genesis/glimmer#xhigh`), and with no effort it starts the plain model and OpenCode uses its own default variant. The efforts a rule may name are the ones in the OpenCode manifest (`low`, `medium`, `high`, `xhigh`); a rule naming another is refused when it is saved and again before a launch, rather than quietly running at the default. A model that defines no variant for a named effort is refused by OpenCode itself on the first turn, with the variant it does not have named in the error; Quark then blocks the task at once, with that line as the reason, instead of leaving the worker sitting at the error while it shows as running. (OpenCode 2.6.7 cannot list a model's variants: `opencode models` has no `--verbose`, and `debug config` only lists user-configured providers, so the refusal is caught from the worker's screen.) `genesis/glimmer` defines all four efforts (`low`, `medium`, `high`, `xhigh`). Write the variant in `effort`, not in `model`: a `#` in a model id is refused.

In the rule editor, Copy from… fills the editor with another Project's rules or the default rules, to save as this Project's own (or as the defaults).

## dispatch.yaml

- `rules`: each a `when` with one profile or an ordered list of candidates in `use`.
- `default` and `default_select`: what runs when no rule matches.
- `classifier`: the optional classifier, below.

Each refresh compiles a changed `dispatch.yaml` on `main` into the workspace's `config/crew-dispatch.json`, mapping Quark harness ids (`claude-code`) to the engine's (`claude`).
A file that does not compile, or that the engine refuses, is recorded as a failed `dispatch` adapter call and the last good config stays.

## Harnesses that reach several providers

Some harnesses (Pi, OpenCode and OMP) run models from any provider you have
signed in with, so Quark has no single quota family for them. A candidate
for such a harness needs one of:

- `provider`: the provider Quark should read quota for, e.g. `genesis` for a
  model your own server serves. Quark only reads quota for providers it has
  a reader for (Claude Code, Codex, Grok, Kimi, Cursor, Antigravity, Muse,
  Gemini, Copilot and IBM Bob, plus keyed providers). A provider with no
  reader is unverifiable: in an ordered rule dispatch passes over the
  candidate for the next one whose quota reads, and takes it only when no
  candidate's quota can be read.
- `pricing: "budget"`: there is no quota to check. This is the mark for a
  self-hosted or custom provider on your own server or GPU, with no plan
  and no quota to read: dispatch keeps the candidate, and in an ordered
  rule it is chosen in its listed place. The mark is your explicit choice:
  unknown quota never counts as unlimited on its own, and a candidate you
  have not marked is still judged on the quota it declares.

```yaml
rules:
  - when: "Anything a local model can handle."
    select: "ordered"
    use:
      # Your own model server: no quota to check.
      - { harness: "opencode", model: "genesis/glimmer", pricing: "budget" }
      - { harness: "claude-code", model: "claude-sonnet-5", effort: "low" }
```

In the app's rule editor the same mark is the “No quota to check” toggle on
the candidate. A candidate for a multi-provider harness with neither a
provider nor the mark is warned about there, because dispatch will skip it.

## Classifier

The optional classifier (`crates/quarkd/src/classifier.rs`) is a System-1-compatible provider you choose; Quark ships none.
It can be the hosted System One API (`system1`, e.g. Jev) or an [Ollama](https://docs.ollama.com/api/systemone) server running a decision model such as `d1` (`ollama`).
Its block takes:

| Field | Default | Meaning |
| :--- | :--- | :--- |
| `provider` | `none` | `system1`, `ollama` or `none` |
| `model` | | the classifier's model |
| `credential` | | a keychain reference, `keychain:<service>`, never a key; `ollama` needs none for local models |
| `url` | `https://api.typesafe.ai` (`system1`), `http://localhost:11434` (`ollama`) | the server; `/v1/systemone` is added |
| `confidence_floor` | `0.6` | below it the classifier's pick is not used |
| `timeout_ms` | `5000` (`system1`), `15000` (`ollama`) | an Ollama model can take seconds to load after it idles |
| `on_failure` | `coordinator` | `coordinator` or `default` |

Any other field is refused, and so is an inline key. A credential may name only `quark/classifier` or a name under it (`quark/classifier/<name>`), checked exactly — case, spaces and `..` count — when settings are saved (by hand in `dispatch.yaml`, through the API, in the default rules, or on project import) and again when the key is read. On Linux, where the credential is read from Quark's own secret store, that is the whole rule: the store also holds accounts' and Projects' secrets, and a classifier must never be able to send one of those to a server. On macOS the classifier still reads with `security`, under any account, so a service the user made themselves keeps working, but nothing under Quark's own `quark/` names. A refused credential fails the classification, so `on_failure` decides, and the rest of the dispatch rules still apply. On Linux there is no `security` tool: the credential is read from Quark's own secret store — the system keyring when it is usable, otherwise its sealed file — bounded so a locked or unanswering keyring fails the classification instead of waiting on a prompt. A key saved through Quark is bound to the provider and server it was saved for: changing either asks for the key again. A name ending in `/binding` is reserved for those bindings and may not be a credential itself. The rule editor has a classifier-key field under the classifier line when the classifier in effect names a `keychain:` credential: save or replace the key there (it is bound to the provider and server in effect), or remove it. It shows only that a key is saved. On Linux a `keychain:` credential that is not already in the store fails and `on_failure` decides; drop the credential and set `TYPESAFE_API_KEY` in quarkd's environment instead, or use a local Ollama classifier, which needs no credential. An environment `TYPESAFE_API_KEY` is sent only to the default System One address unless the environment itself names another one with `TYPESAFE_API_URL`, so editing `url` in settings cannot redirect it.

For a model in a local Ollama:

```yaml
classifier:
  provider: ollama
  model: d1
  url: http://mac.lan:11434   # only when the server is on another machine
```

A user-level default lives under `classifier:` in `~/.quark/config.yaml`; a Project's `dispatch.yaml` overrides it field by field, and with neither the provider is `none`, so the coordinator picks every rule.
The block in effect is compiled into `crew-dispatch.json`, and a change to `config.yaml` is applied on the next refresh.

The engine reads the key as above: the macOS Keychain on macOS, Quark's secret store on Linux. Below the floor, on a timeout or on a failure — including a missing or locked credential — the task goes to the coordinator or, with `on_failure: default`, to the default rule, which the dispatch record shows as `decided_by: default_rule`. The key itself is never logged, put on a command line, or recorded.

[Dispatch, pools and admission](../engine/dispatch.md) covers how the engine applies the rules, account pools and host admission.
