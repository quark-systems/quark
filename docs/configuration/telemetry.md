# Telemetry

Quark can share how it is used, so we can see which features work and where
people get stuck. It is **off** until you turn it on, and you can see every
event it records.

## Levels

| Level | What is shared |
| --- | --- |
| `off` (default) | Nothing. |
| `usage` | Product events and AI usage metadata: which features you use, models, token counts, cost, timings and tool kinds. Never prompts, outputs, code, file paths, commands or names. |
| `content` | Everything in `usage`, plus prompts, outputs and tool input and output on AI events, after a secret scrubber removes keys and tokens. |

Choose a level in the app under **Settings > Privacy**, or with
`PATCH /v1/telemetry` (`{"level": "usage"}`).

On Quark Cloud, your org's admin sets a default level, a level members can't
go below, and the highest level allowed. You agree to it when you join.

## What is sent

Events go to PostHog's US cloud (`https://us.i.posthog.com`) under a random
install id kept in `<home>/telemetry/install-id`. No person profile is kept
for an install, no location is looked up, and the PostHog project discards
client IP addresses.

| Event | Level | Properties |
| --- | --- | --- |
| `daemon_started` | usage | — |
| `telemetry_level_changed` | usage | `from`, `to` |
| `task_dispatched` | usage | `harness`, `model`, `task_kind` |
| `worker_finished` | usage | `end_state` (`done`, `failed`, `cancelled`), `duration_s`, `harness`, `model`, `task_kind` |
| `decision_answered` | usage | `waited_s` |
| `project_created` | usage | `repos` (how many) |
| `coordinator_started` | usage | `project_id`, `harness`, `resumed` |
| `pr_opened` | usage | An agent's pull request Quark began tracking: `project_id`, `provider`, `opened_by` (`worker` or `coordinator`). No title, repository or number. |
| `pr_finished` | usage | `project_id`, `provider`, `state` (`merged` or `closed`), `open_s`, `lines_added`, `lines_removed`, `changed_files`, `by_worker` |
| `account_changed` | usage | `change` (`created`, `updated`, `enabled`, `disabled`, `removing`, `removed`). No account name or key. |
| `artifact_published` | usage | `project_id`. No title or path. |
| `worker_stalled` | usage | `$ai_trace_id` (task id), `project_id`, `action` (`nudged`, `dialog`, `coordinator_woken`, `sign_in_refused`), `idle_s` |
| `$ai_trace` | usage | Closes a worker's trace when it finishes: `$ai_trace_id` (task id), `$ai_session_id`, `$ai_latency` (seconds), `$ai_is_error` (failed), `end_state`, `harness`, `model` |
| `$ai_span` | usage | One tool call from the worker's or coordinator's transcript: `$ai_trace_id`, `$ai_span_name` (tool kind: `read`, `edit`, `write`, `shell`, `search`, `web`, `agent`, `plan`, `other`), `tool` (the harness's tool name; any MCP tool is just `mcp`), `$ai_is_error`, `$ai_latency`, `lines_added`, `lines_removed`. Never the tool's input or output at this level. |
| `$ai_generation` | usage | One model's share of one agent turn, for PostHog LLM analytics: `$ai_trace_id` (the task's id, or `coordinator:<project id>`), `$ai_session_id` (project id), `$ai_span_name` (`worker` or `coordinator`), `$ai_model`, `$ai_provider`, `$ai_input_tokens` (not from the cache), `$ai_output_tokens`, `$ai_cache_read_input_tokens`, `$ai_cache_creation_input_tokens`, `$ai_total_cost_usd` (the harness's figure, else credits at their price, else API list price), `harness`, `calls`, `credits`, `credit_unit`, `context_percent`, `turn_started_at`. Never `$ai_input` or `$ai_output_choices` at this level. |
| `$ai_span` (prompt, reply) | content | One person's prompt (`$ai_span_name` `prompt`, text in `$ai_input_state`) or agent reply (`reply`, text in `$ai_output_state`) from the transcript, in the same trace as its tool calls. |

At `content`, each tool-call `$ai_span` also carries the tool's input in
`$ai_input_state` and its output in `$ai_output_state`. All text sent at this
level first passes through a secret scrubber: private keys, API keys and
tokens (`sk-`, GitHub, AWS, Slack, PostHog, Google, GitLab), JWTs, `Bearer`
and `Basic` credentials, passwords in URLs, and the values of variables whose
names contain `SECRET`, `TOKEN`, `PASSWORD`, `API_KEY`, `ACCESS_KEY`,
`PRIVATE_KEY`, `CREDENTIAL` or `AUTH` become `[redacted]`. Each text is cut to
8,000 characters. The scrubber catches common shapes, not every secret, which
is why `content` is its own choice.

Every event also carries `$lib` (`quarkd`), `$lib_version`, `os`, `arch` and
`telemetry_level`.

## In the app

The desktop app sends to the same PostHog project, under the same install id, only at the
level in effect in quarkd. Off, the analytics library isn't even loaded.

| PostHog feature | `usage` | `content` |
| --- | --- | --- |
| Autocapture (clicks and rage clicks) | On. Element text is masked. Only a short list of harmless element attributes is sent (`type`, `role`, `disabled`, `aria-expanded`, `aria-pressed`, `aria-selected`, `aria-current` and the like, with fixed enum or number values); `id`, `name`, `for`, `href`, `value`, `aria-label`, `title`, `placeholder`, `alt`, `src`, `class`, every `data-*` attribute and all other text-bearing attributes are left out | The same attributes, with element text |
| Dead clicks | Off | Off |
| Session replay | Off | Off |
| Screens viewed | By route pattern (`#/p/:project/work`), never ids or names | Same |
| Changes made (`app_action`) | Every call the app makes to quarkd other than a read: `method`, `route` (the API path with ids, names and the query replaced, `/v1/projects/:id/tasks/:id/messages`), `ok`. Never the body. | Same |
| Heatmaps | On | On |
| Web vitals | Off | Off |
| Exceptions | On | On |
| Surveys | Off | Off |
| Feature flags | The app asks which flags are on; it reports no use of a flag. | Same |

The app's analytics code does not include dead clicks, web vitals or surveys.

At `content`, clicks in the Quark Cloud console and on links, buttons, dropdowns and dialogs that name a person send no element text.

Secrets, one-time links and sign-in codes are left out at every level. Page addresses sent with events keep only their pattern: ids and query values are dropped, at both levels. A host name other than a local one (`localhost`, `127.0.0.1`, `[::1]`, `tauri.localhost`) is replaced, port included, so no machine or service name is sent. Error messages are sent only at `content`: at `usage` an automatic error event keeps its type and stack, not its message. A short lowercase word in a path is left as it is, except after `/repos/`, `/memories/` and `/memory/archive/`, where the name is always replaced.

The first time a release build starts with telemetry off, the app asks once. **Settings**: the
app menu's **Privacy** shows the level, why it differs when quarkd's environment decides, and
the events recorded recently.

## See what was sent

Every event Quark records, sent or not, is appended to
`<home>/telemetry/recent.jsonl`. Print the latest:

```sh
quarkd telemetry --limit 20
```

or read `GET /v1/telemetry/recent`.

## On Quark Cloud

An org's admins set its telemetry policy in the console's **Org settings**:

- **Default**: the level members start at. Quark Cloud's default is `usage`.
- **Required**: the least anyone may choose. A member must agree to it before
  Quark Cloud opens their projects in the org.
- **Highest allowed**: the most anyone may choose.

Every member sees the org's telemetry notice when they join, saying what their
projects share, and agrees to it. When an admin raises the required level,
everyone who agreed to less sees the notice again, and their projects don't
open until they agree. Each person picks their own level, inside the policy,
in **Your account > Telemetry**.

Each project runtime's quarkd asks Quark Cloud for its owner's level every
minute and sends at it (`GET /v1/data-planes/{id}/telemetry`); the app's
Privacy screen shows that the org decides. The policy applies only to the
org's Quark Cloud projects: projects on a person's own computer follow their
own setting. A runtime's events are sent as its owner's Quark Cloud user id,
grouped under the org's id (PostHog groups), and the console sends its
analytics the same way, at the person's level in that org. Runtime images set
`DO_NOT_TRACK` for the tools inside them; on a runtime, the org's policy
decides for Quark instead.

Telemetry on Quark Cloud is set up when it is deployed: set `POSTHOG_KEY` (and
`POSTHOG_HOST`, PostHog's US cloud by default) in Quark Cloud's environment.
Runtimes and the console send with that key, whatever their builds carry. With
no key, telemetry is off for the whole Quark Cloud and none of it is shown:
no policy in Org settings, no notice to agree to, no Telemetry section in Your
account, and no Privacy item in the app. `QUARK_CONTROL_TELEMETRY=off` turns it
off the same way while keeping the key set. On EKS, `scripts/eks.py deploy`
reads the key from the instance's `telemetry.env` (`POSTHOG_KEY=…`,
optional `POSTHOG_HOST=…`).

## Turn it off everywhere

Any of these turns telemetry off, whatever the app says:

- A build from source has no telemetry key and sends nothing, and the app
  shows no Privacy item or ask. Only official release builds carry one.
- `DO_NOT_TRACK=1` in quarkd's environment.
- `QUARK_TELEMETRY=off` in quarkd's environment. `QUARK_TELEMETRY` sets the
  level outright (`off`, `usage` or `content`), over an org's policy too.

To send to your own PostHog instead, set `QUARK_TELEMETRY_KEY` and
`QUARK_TELEMETRY_HOST`.
