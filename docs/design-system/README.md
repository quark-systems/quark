# Quark Systems

One look for the Quark Systems family: **Quark**, which runs coding agents, and **Gluon**, which governs the architecture they produce. Both are tools people keep open all day beside their agents, so the look is quiet and dark-first. Color appears only where it means something.

The values come from the Quark shell mock, taken exactly as they appear there. Gluon adds its own mark and a small set of governance components (tiers, radar rings, rule states, AI involvement, clocks and accuracy). Everything else is shared.

## Content fundamentals

Write from the reader's side of the screen. People decide, sign, promote and revoke; they do not "submit payloads" or "update config".

- **Questions as titles.** A decision is titled with the question it answers: "Allow Acme Search to call the billing API directly?", not "Billing API access request".
- **Buttons say what happens.** "Sign and close", "Promote to enforcement", "Wait a week". Never "Submit", "OK" or "Confirm".
- **Plain numbers with their basis.** "212 compared, 212 agreed, 0 differed." "2.1% false positives over the last quarter." Never a bare percentage.
- **Name the agent and the rule.** "Drafted by the build agent from rule `radar.datastore`." A reader can always tell what a machine said from what a person decided.
- **Content is evidence.** Text quoted from pull requests, issues and agent sessions is shown as data in evidence lists, never styled as instructions or as Gluon's own voice.
- **Invented examples only.** Docs and mocks use Acme, ExampleVectorDB and other made-up names. Nothing from a real organization.

## Visual foundations

- **Ground and surfaces.** `bg` for the main column, `bg-rail` for side panels, `bg-nav` for the left list and chart cards, `bg-field` for inputs and list rows. Surfaces are separated by `line`, never by shadows. The system has no shadows.
- **Type.** The system sans (`font-sans`: SF Pro on macOS, Segoe UI on Windows) for everything, JetBrains Mono (`font-mono`) for ids, rule names, pack versions, model names and keyboard hints. These are the app's own stacks, so mocks and the app read the same. The logo lockups are outlined art and keep their IBM Plex Sans letterforms. Base size is 13px (`body`). Section labels are 11px uppercase at 0.04em (`label`). One `display` question per view.
- **Color has jobs.**
  - `action` (blue): the primary button, focus rings and the Enforcement state. One primary button per view.
  - `agent` (purple): anything an agent said, drafted or recommends. It is never used for emphasis alone.
  - `ok`, `busy`, `warn`, `danger`: state only.
  - `quark`, `gluon`: product identity only.
- **Fields.** Text inputs and textareas sit on `bg-field` with a `line-input` border, the one line token strong enough (3:1) to mark a control edge; `line` and `line-control` stay for dividers and buttons. Every field shows its label; the placeholder is only an example of the value. Errors carry an icon and a sentence, with the `danger` border as the second signal.
- **Lists.** Records live in `Table`: a `bg-field` box with a sticky `bg-nav` header, `line-row` hairlines, 44px rows (34px dense) and a `Pagination` under it in one of three modes (pages, cursor, load more). Sort and selection read without color: an arrow and `aria-sort`, a checked box and `aria-selected`. Wide tables scroll sideways inside their box with the first column pinned; the page never scrolls sideways.
- **Detail.** One record's detail opens in a `Drawer` on the right rail (`bg-rail`, `drawer-width`), inline beside the list or as an overlay over a `bg-scrim` on narrow screens; never a full page. Machine text in it (payloads, rule source) is a `CodeBlock` on `bg-nav`; fields are a `FieldList`. Choices from a fixed set are a `Select` in the same field wrapper as `TextInput`.
- **Waiting.** A page or app that is not ready yet shows `QuarkLoader`: the Quark mark tracing itself while three quarks orbit it, a title that says what is happening and a line that changes every few seconds. Full size before the app frame exists (waking, getting ready, signing in), `compact` for a page or panel loading inside the frame. Never a bare spinner page, a blank page or a gateway error. A list that is loading keeps its own skeleton rows (`Table` state `loading`), and a button that is working keeps its label with a small spinner. Motion stops under reduced motion; the title still says what is happening.
- **Shape.** Radii step from 3px (bars) to 12px (option cards and callouts), with pills for filters and counts. Controls are 30, 34 or 38px tall; clickable rows are at least 44px.
- **Layout.** A 280px left list, a 64px header with tabs, a main column capped near 760–780px for reading, and a right rail for evidence or detail. Sibling groups use `gap`.

## Gluon's semantic sets

Each set reads without color, because shape or fill level carries it and color is a second signal.

| Set | Values | Carried by |
|---|---|---|
| Tier | T0 Cleared, T1 Advice, T2 Board | Fill level: outline, tint, solid ink (`TierChip`) |
| Radar ring | Adopt, Trial, Assess, Hold | Position glyph from center outward, then green, blue, amber, red (`RingChip`) |
| Rule state | Guidance, Observation, Enforcement | Pips filled up to the state; only Enforcement is blue (`RuleState`) |
| AI involvement | AI-drafted, AI-assisted, Human-authored | Solid purple, purple outline, neutral outline (`AiLabel`) |

Purple keeps the meaning it has in Quark: an agent is involved. That is why "Recommended" and AI-drafted share it.

## Logos

Quark Systems makes the tools that run AI software factories. Every mark is a **cell**: a rounded frame with one corner cut open where finished work leaves. Each product keeps the cell and puts its own figure inside.

- **Quark Systems:** one unit inside the cell. Drawn in `ink`.
- **Quark:** two units at work and a third in the opening. Drawn in `quark`.
- **Gluon:** a closed inner cell holding one unit, for work kept inside the rules. Drawn in `gluon`.

Use the `-on-dark` or `-on-light` file for the theme. Below 24px (the navigation's brand row, favicons, the menu bar) use the `-small` drawing, which has a thicker frame and fewer, larger figures. Lockups pair the mark with the lowercase wordmark in IBM Plex Sans SemiBold, already outlined. A new product keeps the cut-corner cell and stroke weight and adds one figure made from the same parts. Never close or round the cut corner, and never draw a product's figure in another product's color. The SVG masters also live in the quark repo under `docs/brand/`.

Raster versions (app icons, web and touch icons, avatars and social previews) are in the `Images` assets.

## Harness marks

Quark names the coding agent behind each worker with that vendor's mark (Claude Code, Codex, Kiro CLI, IBM Bob and the others), shown at 14–16px beside the worker's name. The `Harnesses` assets hold every mark in an `-on-dark` and an `-on-light` version. Pick the file by the app's theme, never by `prefers-color-scheme`, because an icon that follows the OS can vanish when the app's theme differs from it. One-color marks use `ink`, and brand-colored marks keep their color. These marks belong to their vendors. Never recolor them, never put them in a product color, and never use one as a Quark Systems mark.

## Iconography

Use the `Icon` component: 16px outline glyphs on a 16 grid, `stroke-width` 1.8, round caps and joins, `currentColor`. It is the same set as the app's `ui/Icon.tsx`; add a glyph to both when a screen needs a new one, never hand-draw SVG in a screen. An icon never shrinks in a flex row (the text beside it truncates instead), and a text glyph (☁, ✕, ●) never stands in for an icon. Icon-only buttons are `IconButton`, which requires a label. No emoji anywhere. Product marks are not icons: they come from the Logos assets below.

## Artifacts and the Library

Agents publish **artifacts** (documents, pages, diagrams, images, data, files) into a Project's **Library**; every publish is a new **version**, and people leave **comments** that go back to the agent. Avoid "attachment", "canvas" or "output" for an artifact.

- `ArtifactCard` in a grid (or rows in a `Table`) on the Library tab, `SegmentedControl` for Grid / List.
- An open artifact is a closable `Tabs` tab in the project panel, its title after its `KindMark`.
- A document reads in `Prose`; a page runs in a sandboxed frame with no network.
- Versions pick from a `Select`; Compare uses the `diff-*` tokens.
- Comments are a `CommentThread`; anchored text is `mark` with a `mark-line` underline.
- A message about an artifact carries an `ObjectRef` of kind `artifact` with Open and Compare.

## Activity

A project's **Activity** tab is its whole run as one timeline: people's messages, the coordinator's replies and orchestration, workers, PRs, decisions, memories, issues and artifacts.

- Use an `ActivityLog` with the rail from `railFor`. Workers get their own lanes that fork and merge, and `ActivityChip`s name what each moment is about.
- Decisions and memories that wait on a person show their card in place and are pinned above the log until answered. They are the same objects the coordinator transcript shows.
- Filters are a `SegmentedControl`: All, Talk, Workers, Changes, Needs you.
- QuarkBar's Activity menu and the iOS Activity rail read the same entries.

## Settings

A project's **Settings** is one page of seven groups, in the order a project is set up: General, Repositories, Coordinator, Dispatch, Verification and merging, Notifications and automation, then Hide, archive or delete.

- The groups are a `SectionNav` down the left, each with its own symbolic `Icon` (`id-card`, `repository`, `compass`, `fork`, `shield-check`, `bell`, `archive`), never numbers.
- One `SearchBox` looks through every setting by its title, help and the words people use for it, and suggests sections, then settings, to jump to. A jump opens the group and outlines the row (`SettingRow` `focused`); every group and setting has its own link.
- `FilterChip`s narrow the page: All, Changed, Needs attention, Commits to project repo, each with its count.
- Each group is a `SettingGroup` of `SettingRow`s. Controls are the shared ones (`Select`, `TextInput`, `SegmentedControl`, `Badge`, and the app's `Toggle` switch); a setting's tags say Changed, Commits to project repo, or what needs a look.
- Never ask people to edit a config file by hand: a setting the coordinator keeps (verification gates) is shown read-only with a way to ask the coordinator for the change.

## Side chats

A **side chat** is a separate conversation with the coordinator about one thing: a decision, issue, worker, PR, artifact, or nothing in particular. It never enters or interrupts the main coordinator conversation. Call it a "side chat", never a "thread", "fork" or "DM".

- **Three lanes.** The main coordinator is for directing work, side chats are for discussing, and the inbox is for things to keep in mind. Every input in the app belongs to one lane; a screen never opens a second main chat.
- **Starting.** `DiscussButton` on the object ("Discuss"), the dock, or the quick ask (⌘⇧K) on any screen. The dock and the quick ask answer over the screen, in a dialog holding the same side chat view; from anywhere else the chat opens as a closable project panel tab, anchored by an `ObjectRef` of the object it is about.
- **Finding.** The Chats list is `ChatRow`s: title, anchor, last line, `StatePill`, age.
- **Answers** are `CitedAnswer`s: numbered `Cite` chips point at the sources (files, PRs, memories, decisions) listed under the answer, then follow-up chips. A side chat reads and suggests only; any action is a `SuggestionCard` the person confirms.
- **Handing back** is a `BriefCard`, never the transcript. It has Ask, Because, Still open and Sources, and is sent one way, picked in a `Select` beside Send (never tabs, since the fields are the same for each): **Do this** (queued for the coordinator's next turn), **For context** (coordinator inbox), **Remember** (project memory), **Needs a decision** (a decision with options). While the side chat writes it, the card shows at once, pending, with a Drafting pill; the person edits it before it goes. **Send update** sends only what changed since the last brief.
- **While it waits**, a brief queued for a busy coordinator shows as a `QueuedNote` above the main composer, with Edit and Withdraw.
- **Status comes back** as a `Trail` of `StepRow`s on the brief and in the side chat: queued, picked up, worker started, PR opened, done.
- Typing `@` in the main composer offers side chats, then workers and issues, which it only names. Picking a side chat attaches its latest brief above the text: one sent before as a single line, a new one as an editable `BriefCard`, pending while it is drafted. In the conversation the message shows with the `BriefCard` under it.

**State.** Every state has a shape and a word, so color is never the only signal: busy is a dot, needs you a diamond, warning a yellow triangle, done a ring, queued a dashed ring, failed a square, idle a flat dot. Use `StatePill` (or `StateShape` alone in tight rows).

**Comment threads follow this design.** A comment thread on an artifact is a side chat anchored to the quoted words or a pinned element: the same `CitedAnswer` replies, `StatePill` states and `StepRow` trail. Unlike a side chat it acts: Quark answers every comment at once and makes the change as a new version that paints in place, so there is no brief and no recipient to choose. Threads sit in the artifact's margin (`CommentThread`, `ThreadCard`, `CommentPin`), level with their spots; see `components/CommentThread`.

## Agent work

What agents did, are doing and need, told the same way everywhere.

- **Inbox.** Three `Lane`s: Needs you, Running, Failed and done. Every `LaneCard` can be settled in place. Only what waits on a person or went wrong is tinted.
- **Recap.** What happened while you were away: a one-line count, an `EventSpark` of the time away, then the same lanes. It shows once, and only when something happened.
- **Steering.** A message to a busy worker waits above its composer as a `QueuedNote` that says what it waits for, with Cancel to take it back. ⌘↩ sends without waiting. How far the last message came shows in one line, and opens to a `Trail` of `StepRow`s: sent, read, answered.
- **Queue.** What waits for a worker and why, in words ("this Project already runs 3 of its 3 workers"). A `SlotTrack` per account shows who runs where, and an `EventSpark` shows how the line grew.
- **Cost.** A waterfall of `CostBar`s under one `CostKey`: each step is what a message cost, and it starts where the last one ended. Cost is never green or red. An unpriced model says so; it is never shown as $0.

## Dispatch rules

The **Dispatch** rules (project Settings › Dispatch and the app-wide Dispatch screen) are one list of rows, one per rule, then Default. A rule's row shows values, not controls: its name, its When clamped to 2 lines, how it picks (`SegmentedControl` In order / By quota), and its candidates. Editing happens one thing at a time.

- **Candidates are chips.** A `CandidateChip` shows the harness mark, the model (or the harness name when it uses its default), the effort, and tags such as a `FloorTag` or an account pool. A candidate that can't run carries a red mark with the reason on hover.
- **In order is a chain.** `CandidateSet` `mode="ordered"` puts a chevron between chips: the first that can run gets the task.
- **By quota is a pool, never a chain.** `CandidateSet` `mode="pool"` draws a dashed box that says order doesn't matter, and each chip shows the quota it has left. No chevrons, no numbers, no Earlier/Later.
- **A chip opens its editor.** `CandidateEditor` in a `Popover`: harness tiles, model, effort segments, account, and the quota floor as one labelled line ("Skip when quota left for [scope] is below [n] %"), then Earlier/Later (ordered only) and Remove.
- **Models are picked, not typed.** `ModelPicker` lists the models the harness is known to take (its own catalog, or the ones its manifest names) and models already in the rules; **Other** takes any id. A harness that picks its own model says so instead.
- The rule's name and When are edited under its row when it is selected; j/k move, J/K reorder, n adds, x x deletes, as before.

## Instance admin and the fleet

An instance admin (a deployment admin) can change things that cover **every org** on a Quark Cloud. Those pages live under one scope, **Quark Cloud Platform**, so it is always clear when a change reaches beyond one org.

- **Switching scope.** The org `Menu` lists "Your orgs", then an **Instance admin** group with Quark Cloud Platform. Its `ScopeMark` is a dark server tile, never org initials. Inside it the nav is Overview, Fleet, Alarms, Sign-in access, and "Back to <org>".
- **Saying it in words.** Every instance page starts with a `ScopeStrip`: "Instance admin. What you see and change here covers every org on <host>."
- **Numbers.** Headline numbers are `StatTile`s; a tile at a threshold gets `level` warn or crit. Resource use is a `Meter` with the percentage written beside it, yellow at 80, red at 90; unknown is "—", never 0.
- **Where things run.** The fleet is a tree table (`TreeCell`: org → Project → worker host) or a grid of `NodeCard`s. A node's memory is a `StackBar` split by org with a `GroupChip` legend; the same org keeps its color everywhere. History is a `LineChart` with the alarm threshold dashed.
- **One runtime, live.** A runtime's page has a Tree and a Map. The map is a `HostColumn` for the runtime and each worker host, a `WorkerChip` for each coordinator and worker, colored by project, and `MapLinks` from a project's coordinator to its workers. The tree says the same in rows, so nothing is told by color or a line alone.
- **Alarms.** `AlarmRow`s in three sections: **Needs you** (only the instance admin can fix it), **Repairing by itself** (who was told, when it escalates), **Repaired**. `StatePill` gains `warn`, a yellow triangle, for "watching". Repairs are automatic and go to the task owner first, then the org admin, then the instance admin, so alarms carry no repair buttons; their actions are snooze, stop new wakes on a node, and links out.
- **Org privacy.** Instance admins see org and Project names, states and resource use, never content.

## Long text

Names, titles, questions, options, paths and URLs come from people and agents, so any of them can be longer than its box. Text never runs past an edge, onto a neighbour, or stops mid-letter. Each place that shows unbounded text follows one of these rules:

- **Names truncate.** A name or label on one line (a chip, tab, `Badge`, `FilterChip`, `StatePill`, button label, row title, header title, project name) truncates with an ellipsis, and its full text shows on hover once it is cut. Chips and badges are at most 240px wide.
- **Previews clamp.** A card's summary, a row's question or a context paragraph clamps to 2 or 3 lines; the full text is one click away.
- **Answers wrap.** Words people must read whole to act on (a decision's options, follow-up questions, a reply, a brief) wrap onto more lines and never truncate. A decision's options are buttons that grow taller, not wider.
- **Long tokens break.** A path, URL, branch or id longer than its box breaks anywhere rather than overflowing. Code blocks and tables scroll sideways inside their own box instead.
- **Controls keep their size.** In a header bar or row, buttons, pills, counts and timestamps keep their width; the title gives way first, then secondary meta. Meta gives way before a title (a source chip's meta truncates before its title). Where even that cannot fit, a part steps aside (a project's tabs move to their own row, a status pill keeps its shape and drops its word) rather than overlap.
- **Flex children shrink.** A text part inside a flex or grid row has a zero minimum width, so it can shrink instead of pushing the row wider than its parent. Start-aligned stacks cap their children at the stack's width.
- **Never dim to fit.** Cut text keeps its color; no fades or opacity masks over the end of a line.

In the app these rules live in `ui/Fit` (truncate or clamp with the full text on hover), `Button` (one line, or `wrap` for answers), the chip parts, and a base rule that lets long words break. `e2e/longText.spec.ts` walks every screen with a project whose every field is long and fails on any text that spills, overlaps or is cut.

## Token names in the app

The app (`app/src/styles.css`) predates these names and computes most surfaces with `color-mix`. Use this map when moving a value between a mock and the app; new app code should prefer the semantic meaning in the left column.

| Design system | App variable | Notes |
|---|---|---|
| `bg` | `--bg`, `--background` | |
| `bg-nav`, `bg-rail` | `--bg-1`, `--surface-1` | Side panels and cards |
| `bg-raised` | `--bg-2`, `--surface-2` | Secondary buttons, hover |
| `bg-selected` | `--selection-strong` / `--bg-3` | Selected rows, tabs, segments |
| `bg-field` | `--bg-1` | Inputs |
| `bg-scrim` | `--scrim` | |
| `line`, `line-row` | `--line`, `--stroke` | |
| `line-control`, `line-strong` | `--line-2`, `--stroke-strong` | |
| `ink`, `ink-2` | `--fg`, `--text` | |
| `ink-3` | `--fg-dim`, `--text-dim` | |
| `ink-4` | `--fg-faint`, `--text-faint` | |
| `on-fill` | `--on-tone` | |
| `action`, `quark` | `--accent` | |
| `action-tint` | `--accent-soft` | |
| `link` | `--link` | |
| `agent` | `--violet`, `--tone-needs-you` | |
| `ok` / `busy` / `warn` / `danger` | `--green` / `--blue` / `--yellow` / `--red` | Also `--tone-ready`, `--tone-busy`, `--tone-failed` |
| `idle` | `--tone-idle` | |
| `diff-*` | `--diff-*` | Same names |
| `kind-*` | `.artifact-mark-*` tones | |
| `mark`, `mark-line` | none yet | |
| `ok-line`, `busy-line` | none yet | Borders for done and busy states in side chat parts |
| `radius-sm` / `radius-md` / `radius-xl` | `--radius-s` (6px) / `--radius-m` / `--radius-l` | The app's small radius is 6px, the system's 4px |
| `control-sm` / `control-md` | `--control-height` (32px) | IconButton is 30px in both |
| `font-sans`, `font-mono` | `--sans`, `--mono` | Same stacks |


## Using it

Load `tokens.css` (generated from `tokens.json`; never edit it by hand), `components/bundle.css`, React 18 and `components/bundle.js`; components are on `window.QS`. Mocks that do not mount components use the same token names as CSS custom properties (`var(--agent)`, `var(--radius-xl)`).
