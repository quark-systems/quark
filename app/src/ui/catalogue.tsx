// The component catalogue: one entry per shared part in `src/ui`, with when to use it, its
// contract and a live example. The same entries render the catalogue page (`#/catalogue`).
import React, { useState } from "react";
import type { Decision } from "../api";
import { useStore } from "../store";
import { AttachButton, AttachmentList, AttachmentChip, Button, ButtonLink, ControlRow, CoordinatorMark, Disclosure, Field, FieldError, FieldHint, FolderPicker, Form, ImagePreview, FormActions, FormError, OptionCards, Select, TextArea, TextInput, Toggle, UsageMeter, Menu, CountBadge, BeadMarkdown, BeadText, ObjectRef, ActivityLog, ActivityChip, railFor, ProjectLabel, ProjectMark, ArtifactCard, KindMark, Icon, ICON_NAMES, IconButton, SegmentedControl, DecisionCard, DecisionEvidence, Kbd, Row, SectionLabel, StatusDot, Tone, Badge, FilterChip, SearchBox, SectionNav, SettingGroup, SettingRow, Highlight, StatePill, StateShape, StepRow, Trail, Cite, CitedAnswer, SuggestionCard, BriefCard, QueuedNote, ChatRow, DiscussButton, Fit, Popover, CandidateChip, CandidateSet, FloorTag, CandidateEditor, ModelPicker, QuarkLoader, WaitingForQuark, WAKING_LINES, Dialog, Spinner, Banner, ToastProvider, useToast, PersonMark, ProductMark, AgentRow, SetupList, SecretField, CopyField, SecretBox, TokenInput, RolePicker, StatTile, UsageBar, EmptyState, Drawer, Facts, inviteeKind, Meter, ScopeMark, ScopeStrip, AlarmRow, StackBar, NodeCard, GroupChip, TreeCell, LineChart, HostColumn, WorkerChip, MapLinks, mapWidth, mapHeight, Lane, LaneCard, EventSpark, CostBar, CostKey, SlotTrack, Attribution } from ".";
import type { OrgRole, SecretState } from ".";
import { AgentStartRow } from "./AgentStarts";

export interface CatalogueEntry {
  /** The export's name in `src/ui`. */
  name: string;
  when: string;
  contract: string;
  example: () => React.ReactNode;
}

// A sample decision for the cards below; answering it from here reaches whatever daemon is connected.
const SAMPLE: Decision = {
  id: "catalogue-sample", number: 14, project_id: "catalogue", task_id: null, question: "Switch slice 2 (dispatch) to the native engine?",
  state: "open", opened_at: new Date(Date.now() - 4 * 60_000).toISOString(),
  brief: {
    context: "Slice 2 has run in shadow for 7 days and agreed with firstmate on all 212 dispatches. Firstmate keeps running beside it for a week.",
    options: [
      { label: "Switch now", consequence: "Merges #95. Slices 3 and 4 can start their shadow window today." },
      { label: "Wait a week", consequence: "Shadow keeps comparing. Slices 3 and 4 stay blocked." },
    ],
    recommended: "Switch now", recommended_why: "No disagreements in 212 dispatches, and switching back is one setting.",
    asked_by: "coordinator", blocks: ["https://github.com/quark-systems/quark/pull/95"],
    evidence: [{ label: "Shadow comparison, last 7 days", url: null }],
  },
  answer: null, answered_by: null, answered_at: null, answered_via: null, answer_why: null,
  outcome: null, acted_at: null, rule_id: null, made_rule_id: null,
};

// A short run for the activity log examples: a worker branches off, fails a test, retries.
function ActivityLogExample() {
  const now = Date.now();
  const at = (m: number) => new Date(now - m * 60_000).toISOString();
  const rows = [
    { worker: null, starts: null },
    { worker: null, starts: "w1" },
    { worker: "w1" },
    { worker: "w1" },
    { worker: "w1" },
  ];
  const { rows: rail, lanes } = railFor(rows);
  const items = [
    { key: "1", at: at(12), dot: "person" as const, who: "Matt", kind: "message", text: "The export button does nothing on Safari." },
    { key: "2", at: at(11), dot: "info" as const, who: "Coordinator", kind: "start", text: "Started export-fix", chips: <ActivityChip>export-fix</ActivityChip> },
    { key: "3", at: at(8), dot: "info" as const, who: "export-fix", kind: "report", text: "Swapped the data URL for a Blob URL", chips: <ActivityChip>ExportButton.tsx</ActivityChip> },
    { key: "4", at: at(5), dot: "failed" as const, who: "export-fix", kind: "result", badge: { label: "Failed", tone: "failed" as const }, text: "The WebKit test failed: the URL was revoked before the click." },
    { key: "5", at: at(1), dot: "running" as const, who: "export-fix", kind: "report", badge: { label: "Running", tone: "busy" as const }, text: "Revoking the URL after the click settles" },
  ].map((it, i) => ({ ...it, rail: rail[i] }));
  return <ActivityLog items={items} lanes={lanes} className="max-h-[320px] rounded-m border border-line" follow={false} />;
}

// The first loaded project, so the label examples show a real icon, colour and name.
function useSampleProject(): string {
  return useStore((s) => Object.keys(s.projects)[0]) ?? "catalogue";
}

function ProjectLabelExample() {
  const id = useSampleProject();
  return <div className="cat-inline">
    <ProjectLabel project={id} size="lg" /><ProjectLabel project={id} /><ProjectLabel project={id} size="sm" /><ProjectLabel project={id} size="sm" link />
  </div>;
}

function ProjectMarkExample() {
  const id = useSampleProject();
  return <div className="cat-inline"><ProjectMark project={id} size="lg" /><ProjectMark project={id} /><ProjectMark project={id} size="sm" /></div>;
}

function SegmentedExample() {
  const [v, setV] = useState<"grid" | "list">("grid");
  return <SegmentedControl label="View" value={v} onChange={setV}
    segments={[{ value: "grid", label: "Grid", icon: <Icon name="grid" />, iconOnly: true }, { value: "list", label: "List", icon: <Icon name="list" />, iconOnly: true }]} />;
}

function MenuExample() {
  const [size, setSize] = useState("comfortable");
  const [dense, setDense] = useState(false);
  return (
    <Menu label="View options" trigger={<Button>View: {size}</Button>} groups={[
      { label: "Density", value: size, onChange: setSize, options: [{ value: "comfortable", label: "Comfortable" }, { value: "compact", label: "Compact" }] },
      { checkbox: { label: "Show archived", checked: dense, onCheckedChange: setDense } },
      { actions: [{ label: "Reset to defaults", onSelect: () => setSize("comfortable") }] },
    ]} />
  );
}

function FolderPickerExample() {
  const [path, setPath] = useState("");
  return <FolderPicker value={path} onChange={setPath} title="Choose a folder" label="Folder" />;
}

const SAMPLE_IMAGE = "data:image/svg+xml," + encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="120"><rect width="240" height="120" rx="12" fill="#5b8def"/><text x="120" y="68" font-family="sans-serif" font-size="20" fill="white" text-anchor="middle">Zoom me</text></svg>');

function ImagePreviewExample() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button onClick={() => setOpen(true)}>Preview image</Button>
      <ImagePreview open={open} onOpenChange={setOpen} title="sample.svg" images={[{ src: SAMPLE_IMAGE, label: "Sample", alt: "A sample picture" }]} />
    </>
  );
}

function AttachmentsExample() {
  const [items, setItems] = useState<AttachmentChip[]>([
    { path: "/Users/you/.quark/attachments/p/1/pasted-20261029-2101.png", name: "pasted-20261029-2101.png", bytes: 184_320, image: true, preview: SAMPLE_IMAGE },
    { path: "/Users/you/.quark/attachments/p/2/crash.log", name: "crash.log", bytes: 5_210, image: false },
  ]);
  return (
    <div className="composer" style={{ margin: 0, maxWidth: 420 }}>
      <AttachmentList items={items} onRemove={(p) => setItems((l) => l.filter((a) => a.path !== p))} />
      <AttachButton onFiles={(files) => setItems((l) => [...l, ...files.map((f, i) => ({ path: `${f.name}-${Date.now()}-${i}`, name: f.name, bytes: f.size, image: f.type.startsWith("image/") }))])} />
      <textarea rows={1} aria-label="Message" placeholder="Paste an image or drop files here" />
    </div>
  );
}

function SelectExample() {
  const [v, setV] = useState("high");
  return <Select value={v} onValueChange={setV} aria-label="Effort"><option value="">Default effort</option><option value="low">low</option><option value="high">high</option></Select>;
}

function OptionCardsExample() {
  const [v, setV] = useState<"single" | "light">("single");
  return <OptionCards name="cat-preset" value={v} onChange={setV} options={[
    { value: "single", label: "Same for every worker", description: "Every worker runs the agent above." },
    { value: "light", label: "Low effort for small edits", description: "Renames and typo fixes run at low effort." },
  ]} />;
}

const TONES: Tone[] = ["busy", "needs-you", "ready", "failed", "parked", "idle"];

export const CATALOGUE: CatalogueEntry[] = [
  {
    name: "Attribution",
    when: "Who is accountable for a task or Project and what started it, from the first-start snapshots: the task view (quiet), Project settings, and later agents. Never in task lists or cards.",
    contract: "startedBy and accountable (StartedBy / Accountable, either may be absent or null); quiet renders nothing when accountable is absent, not known, declared or only declared, unless started_by holds a person confirmed by a sign-in. Wording lives in attribution.ts: a declared person is “This computer”, not confirmed by a sign-in; an unknown proof claims neither way.",
    example: () => (
      <div className="flex flex-col gap-3">
        <Attribution
          startedBy={{ kind: "person", person: { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" } }}
          accountable={{ source: "asked", person: { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" } }} />
        <Attribution startedBy={{ kind: "automatic_rule", ref: "rule-42" }} accountable={{ source: "declared" }} />
      </div>
    ),
  },
  {
    name: "AgentStarts",
    when: "Each start of one agent, newest first: a worker's “Why this agent” tab (its task's starts) and Project settings › Coordinator agent (the coordinator's own starts). Never in the header or task lists.",
    contract: "projectId; taskId for one task's starts, else coordinatorOnly lists only kind coordinator entries (asked Project-wide, page 200). watchKey (the task's state and last change) re-reads the list at most three times with growing waits when it changes. Shows the newest five, the rest behind “Show more” (next pages read with before, at most three pages per load). A start with a person (confirmed by a sign-in, or with a proof this version does not know) shows Attribution's wording; a plain start — the person only declared, not known, or missing — shows only when, why, harness and model, with no person, “This computer”, Accountable or Started by. Quiet only for a lone first (spawn) plain start read to the end of the list, or when there are no entries, or an older daemon answers 404/501; any other failure keeps a good list, or is one quiet line with Retry when nothing loaded. Rows show the cause in reader words (started, relaunched, recovered, woken). The section carries data-person-text, so clicks send no element text.",
    example: () => (
      <ul className="m-0 flex max-w-[560px] flex-col gap-0 p-0 font-sans text-s">
        <AgentStartRow entry={{ id: "cat-1", project_id: "catalogue", task_id: null, kind: "coordinator", generation: "gen-cat-1", cause: "relaunch", started_at: new Date(Date.now() - 4 * 60_000).toISOString(), harness: "claude-code", model: "sonnet",
          started_by: { kind: "person", person: { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" } },
          accountable: { source: "asked", person: { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" } } }} />
        <AgentStartRow entry={{ id: "cat-2", project_id: "catalogue", task_id: "cat-task", kind: "worker", generation: "gen-cat-2", cause: "spawn", started_at: new Date(Date.now() - 9 * 60_000).toISOString(), harness: "codex", model: "gpt-5.5",
          started_by: { kind: "coordinator" },
          accountable: { source: "owner", person: { id: "per_grace", name: "Grace Hopper", proof: "oidc" } } }} />
      </ul>
    ),
  },
  {
    name: "BeadText",
    when: "Show daemon or agent text that may name the project's issues by id: worker titles, decision options, questions, notes.",
    contract: "text; project whose issues to look up; link makes each issue a link (never inside a button or another link); short maps shortened ids (e1c) to full ones. An id the text names gets its title beside it, unless the text already says the title.",
    example: () => <span>Next up: <BeadText project="catalogue" text="quark-e1c, after quark-6kq" /> (titles show once the project's issues load)</span>,
  },
  {
    name: "BeadMarkdown",
    when: "Render markdown from an agent (a coordinator message, a decision's context) that may name issues by id.",
    contract: "text; project; inline for one line with no paragraph; as picks the element; short as for BeadText. Each issue named outside code and links becomes a link to it with its title.",
    example: () => <BeadMarkdown project="catalogue" text="Start **quark-e1c** once `quark-6kq` merges." />,
  },
  {
    name: "ObjectRef",
    when: "Show a decision, worker, pull request or artifact that a message is about, such as a message to the coordinator sent from the dock with ⌘↩. Never show the object's id or link as text.",
    contract: "kind: decision | worker | pull-request | artifact | page; tag is its short handle (D-14, #95); title (text or BeadText); status is its state word and tone; href opens it in its project. objectRefs.ts resolves an About line to these from the store.",
    example: () => <div className="cat-inline" style={{ flexDirection: "column", alignItems: "stretch", maxWidth: 480 }}>
      <ObjectRef kind="decision" tag="D-14" title="Switch slice 2 (dispatch) to the native engine?" status={{ label: "Needs you", tone: "needs-you" }} href="#/catalogue" />
      <ObjectRef kind="worker" title="Fix the Safari export button" status={{ label: "Busy", tone: "busy" }} href="#/catalogue" />
      <ObjectRef kind="pull-request" tag="#95" title="Switch dispatch to the native engine" status={{ label: "Merged", tone: "idle" }} href="#/catalogue" />
    </div>,
  },
  {
    name: "ProjectLabel",
    when: "Name a project anywhere: the project header, cards, rows, kickers, crumbs and meta lines. Never write a project's name as bare text or draw its colour another way; select options, search keys and aria labels use projectName().",
    contract: "project is the id; the label reads the project from the store, so a new icon, colour or name shows everywhere at once. size sm (meta lines), md (rows, cards) or lg (the project header); link opens the project; fallback names it before it loads; nameClassName styles the name.",
    example: () => <ProjectLabelExample />,
  },
  {
    name: "ProjectMark",
    when: "A project's icon on its own, where its name is beside it in another slot (the left list's row lead).",
    contract: "project is the id; size sm, md or lg as for ProjectLabel. Reads the icon and colour from the store.",
    example: () => <ProjectMarkExample />,
  },
  {
    name: "ArtifactCard",
    when: "Show one artifact in a Project's library grid, or anywhere a list of artifacts needs more than a row. In a message, use ObjectRef with kind artifact instead.",
    contract: "kind (doc | page | diagram | image | data | file), title, summary, maker in words, version number, updated in words; pinned and archived mark it; href opens it and onOpen replaces a plain click (opening it beside the coordinator).",
    example: () => <div className="artifact-grid" style={{ maxWidth: 640 }}>
      <ArtifactCard kind="doc" title="Migration plan" summary="How we move the event log to the new store, in three steps." maker="Write the migration plan" version={3} updated="4m ago" pinned href="#/catalogue" />
      <ArtifactCard kind="page" title="Release board" summary="Interactive status of the 0.4 release." maker="Coordinator" version={1} updated="2h ago" href="#/catalogue" />
    </div>,
  },
  {
    name: "KindMark",
    when: "Mark an artifact's kind next to its title: in a tab, a version list or a header.",
    contract: "kind: doc | page | diagram | image | data | file; size in px (default 28). Decorative: always pair it with the kind or title in words.",
    example: () => <div className="cat-inline">{(["doc", "page", "diagram", "image", "data", "file"] as const).map((t) => <KindMark key={t} kind={t} />)}</div>,
  },
  {
    name: "Icon",
    when: "Draw one of the app's 16px outline icons. Add a glyph to Icon.tsx instead of hand-drawing SVG in a screen.",
    contract: "name (one of ICON_NAMES); size in px (default 16); label names it for screen readers, else it is decorative. Drawn in the current text color. Never shrinks in a flex row; the text beside it truncates. Never a text glyph (☁, ✕) in its place.",
    example: () => <div className="cat-inline" style={{ flexWrap: "wrap", gap: 10 }}>{ICON_NAMES.map((n) => <span key={n} title={n}><Icon name={n} /></span>)}</div>,
  },
  {
    name: "IconButton",
    when: "A square button with only an icon, in a toolbar or header where space is short. Its label shows as a tooltip and names it for screen readers.",
    contract: "label (required); kind as Button (default quiet); children is the Icon; any button attribute.",
    example: () => <div className="cat-inline"><IconButton label="Pin"><Icon name="pin" /></IconButton><IconButton label="Download"><Icon name="download" /></IconButton><IconButton label="Expand"><Icon name="expand" /></IconButton></div>,
  },
  {
    name: "ActivityLog",
    when: "Show a run as moments in time order: a project's timeline, a worker's steps, a feed across projects. Each worker gets its own lane that branches off and rejoins.",
    contract: "items oldest first ({ key, at, dot, who, kind?, badge?, text, detail?, chips?, card?, group?, rail? }); lanes and each rail from railFor(rows); follows new items unless scrolled up; before for a Show earlier button. A running dot pulses and says Running; never colour alone.",
    example: () => <ActivityLogExample />,
  },
  {
    name: "ActivityChip",
    when: "Name a file, worker, PR or issue inside an activity moment.",
    contract: "children, optional href (a link when it has one), title for the full name.",
    example: () => <div className="cat-inline"><ActivityChip>ExportButton.tsx</ActivityChip><ActivityChip href="#/catalogue">#412 Fix export</ActivityChip></div>,
  },
  {
    name: "SegmentedControl",
    when: "Pick one of two to four views of the same thing, such as Grid or List. For a setting that is on or off, use Toggle.",
    contract: "value, onChange, segments ({ value, label, icon?, iconOnly? }), label names the group. Arrow keys move between segments.",
    example: () => <SegmentedExample />,
  },
  {
    name: "Fit",
    when: "Any text you don't control (names, titles, questions, paths, URLs) inside a bounded box: a row, chip, tab, card or header. Names truncate on one line; previews clamp to a few lines. See Long text in docs/design-system/README.md.",
    contract: "lines (1 truncates with an ellipsis, 2+ clamps); as (the element); title (a fixed tooltip, else the full text shows on hover once cut). Always min-w-0, and long tokens break anywhere. Buttons, chips, ProjectLabel and ObjectRef already apply the rules.",
    example: () => (
      <div className="flex w-[260px] flex-col gap-2">
        <div className="flex min-w-0 items-center gap-2 rounded-m border border-line px-2 py-1.5">
          <Fit className="flex-1 font-medium">Cut a formal iris release from main, then deploy the tagged build to dev</Fit>
          <span className="shrink-0 text-s text-dim">4m ago</span>
        </div>
        <Fit lines={2} className="text-dim">tempo/iris/sandbox/environments/development/gateway-with-the-agentic-presign-route/deploy.sh</Fit>
        <Button wrap kind="primary">Cut a formal release from main, then deploy that tagged build</Button>
        <div className="flex flex-wrap gap-1.5"><FilterChip label="Changed by the coordinator in the last week" count={12} /><Badge>Commits to the project repo on every merge</Badge></div>
      </div>
    ),
  },
  {
    name: "Badge",
    when: "Stick one or two words to a title: Changed, Commits to project repo, Unsaved changes. Not a button and not a count (use CountBadge).",
    contract: "children is the words; tone neutral (default), action for news or a change, agent for something an agent did. One line, at most 240px; longer words truncate with the full text on hover.",
    example: () => <div className="cat-inline"><Badge>Commits to project repo</Badge><Badge tone="action">Changed</Badge><Badge tone="agent">Proposed</Badge></div>,
  },
  {
    name: "FilterChip",
    when: "Narrow a list to one slice of it, with how many are in each: All, Changed, Needs attention. One is selected at a time.",
    contract: "label; count (tabular, optional); selected (aria-pressed); onClick. Put the chips in a role=group with an aria-label. At most 240px; a long label truncates, the count never does.",
    example: () => <FilterChipExample />,
  },
  {
    name: "SearchBox",
    when: "Search a page and jump to what it finds, as on Settings. For running commands use the palette.",
    contract: "value, onChange; label names it; suggestions ({ id, kind?, label, detail? }) show while it has focus, filtered by the caller; onPick(id). Arrow keys move, Enter picks the highlighted (first by default), Escape closes then clears.",
    example: () => <SearchBoxExample />,
  },
  {
    name: "SectionNav",
    when: "List a page's sections down its left side, each a link with an icon, as Settings does with its groups.",
    contract: "label names the nav; items ({ id, label, icon, href, count?, marked?, markLabel? }); current is the selected id or null; onPick runs on click before the link is followed.",
    example: () => <SectionNavExample />,
  },
  {
    name: "SettingGroup",
    when: "Head one group of settings: an icon, a name and the question the group answers, with its rows in one box.",
    contract: "title, question?, icon?; children are SettingRows, divided by lines; id is the anchor a link scrolls to.",
    example: () => (
      <div style={{ width: 520 }}>
        <SettingGroup title="Merging" question="How does work ship?" icon="shield-check">
          <SettingRow title="Merge pull requests when checks pass" help="The coordinator merges this project's pull requests as soon as they are green." control={<ToggleSample bare />} />
          <SettingRow title="Holdout tests" help="Hidden tests that run before a pull request can merge." tags={<Badge>Commits to project repo</Badge>} />
        </SettingGroup>
      </div>
    ),
  },
  {
    name: "SettingRow",
    when: "One setting: what it does, one line of help, its control on the right and anything wider under it.",
    contract: "title, help?, control?, children? (a list or form under the title), tags? (Badges, a problem), query marks the search match in the title, focused scrolls to it and outlines it (after a jump).",
    example: () => (
      <div style={{ width: 520 }} className="rounded-m border border-line bg-surface-1">
        <SettingRow title="Compact the conversation automatically" query="compact" focused={false} help="Quark asks the coordinator to wrap up first."
          tags={<Badge tone="action">Changed</Badge>} control={<ToggleSample bare />} />
      </div>
    ),
  },
  {
    name: "Highlight",
    when: "Mark where a search matched inside a title or suggestion.",
    contract: "text; query (case ignored, the first match is marked).",
    example: () => <span><Highlight text="Merge pull requests when checks pass" query="checks" /></span>,
  },
  {
    name: "StatusDot",
    when: "Mark the state of a worker, project or item with one of the glossary's state words.",
    contract: "tone: busy | needs-you | ready | failed | parked | idle; label overrides the spoken name. Color is never the only cue: pair it with words in the row.",
    example: () => <div className="cat-inline">{TONES.map((t) => <span key={t} className="cat-inline"><StatusDot tone={t} />{t}</span>)}</div>,
  },
  {
    name: "CountBadge",
    when: "Show how many things wait somewhere: decisions on a project, proposals to review.",
    contract: "n (renders nothing at 0); tone needs-you for things waiting on you, accent for news, neutral otherwise.",
    example: () => <div className="cat-inline"><CountBadge n={3} tone="needs-you" /><CountBadge n={2} tone="accent" /><CountBadge n={12} /></div>,
  },
  {
    name: "UsageMeter",
    when: "Show how much of a limit is used: the coordinator's context against its window.",
    contract: "used and max in one unit; mark adds a tick (markLabel on hover) and turns the bar yellow once used reaches it; label names what is measured. Put the numbers in words beside it.",
    example: () => <div style={{ width: 240 }}><UsageMeter used={96_000} max={200_000} mark={140_000} markLabel="Compacts at 140k" label="Context" /></div>,
  },
  {
    name: "Menu",
    when: "Offer a few app-wide actions or one choice from a small set behind a button, such as the app menu's Appearance. Not for picking a form value (use Select).",
    contract: "trigger is a button element with its own aria-label; label names the menu; onOpen refreshes what it lists; width fixes its width when rows vary; a group is a choice (value, options, onChange: the picked one shows a check and the menu stays open), a checkbox (label, checked, onCheckedChange: a switch that also keeps the menu open), checkboxes (several such switches, as a filter's file types) or actions (label, icon, detail, onSelect; description adds a second line, as on a choice; current ticks the one in use when the actions switch between things; aside is a second thing to do with the row, an icon button at its end; danger for removal, last in its own group and ending in … when a Dialog follows; disabled). Groups are split by a line and may carry an uppercase label.",
    example: () => <MenuExample />,
  },
  {
    name: "SectionLabel",
    when: "Head a group of rows in the left list or a section of a page.",
    contract: "children is the label; right holds an optional trailing control.",
    example: () => <SectionLabel right={<CountBadge n={2} />}>Needs you · oldest first</SectionLabel>,
  },
  {
    name: "Kbd",
    when: "Show the shortcut for an action beside it.",
    contract: "keys is the literal text, e.g. ⌘J.",
    example: () => <div className="cat-inline"><Kbd keys="⌘J" /><Kbd keys="⌘K" /><Kbd keys="⌘P" /></div>,
  },
  {
    name: "Row",
    when: "Any selectable line in a list: projects, coordinators and workers in the left list, items in a queue.",
    contract: "href makes a link, else a button with onClick; current marks the open one; lead, title, sub, trail; indent for children; dim for parked.",
    example: () => (
      <div style={{ width: 280 }}>
        <Row lead={<CoordinatorMark />} title="Coordinator" sub="1 decision · 3 workers" current trail={<CountBadge n={1} tone="needs-you" />} />
        <Row indent lead={<StatusDot tone="ready" />} title="attention-model" sub="PR ready · checks green" />
        <Row indent lead={<StatusDot tone="busy" />} title="transcript-search" sub="Running tests" />
        <Row indent dim lead={<StatusDot tone="parked" />} title="usage-ring" sub="Parked until slice 2" />
      </div>
    ),
  },
  {
    name: "Toggle",
    when: "Turn one setting on or off where flipping it is the whole action, such as whether Quark may use an account.",
    contract: "checked; onCheckedChange; label says what it switches (screen readers, tooltip); disabled while saving. Pair it with words that say the state; when turning it off needs a confirmation, keep it on until confirmed.",
    example: () => <ToggleSample />,
  },
  {
    name: "Button",
    when: "An action. One primary per view; quiet for the least likely choice.",
    contract: "kind: primary | secondary | quiet | danger (undoes or removes something); every other prop is a button's. Say what it does: 'Switch now', not 'OK'. buttonClass(kind) gives the same look to other elements. One line that truncates (full text on hover) and never grows past its container; wrap lets an answer people must read whole (a decision's options) run onto more lines.",
    example: () => <div className="cat-inline"><Button kind="primary">Switch now</Button><Button>Wait a week</Button><Button kind="quiet">Open with evidence</Button><Button kind="danger">Revoke the rule</Button></div>,
  },
  {
    name: "ButtonLink",
    when: "An action that navigates, such as Cancel back to a list. Looks exactly like Button.",
    contract: "kind as Button's; every other prop is an anchor's (href).",
    example: () => <div className="cat-inline"><ButtonLink href="#/catalogue">Cancel</ButtonLink></div>,
  },
  {
    name: "Form",
    when: "Any form on a screen. Stacks its fields with the standard gap; screens set only width and padding.",
    contract: "Every prop is a form's. Children are Fields, a Disclosure, a FormError and FormActions last.",
    example: () => (
      <Form onSubmit={(e) => e.preventDefault()}>
        <Field label="Name"><TextInput placeholder="Parser rewrite" /></Field>
        <FormActions><Button kind="quiet">Cancel</Button><Button kind="primary" type="submit">Create</Button></FormActions>
      </Form>
    ),
  },
  {
    name: "FormActions",
    when: "The row of buttons that ends a Form, right-aligned, primary last.",
    contract: "children are Buttons.",
    example: () => <FormActions><Button>Save draft</Button><Button kind="primary">Create project</Button></FormActions>,
  },
  {
    name: "FormError",
    when: "After submitting, when the whole request failed (the daemon refused it). Field problems go on the Field.",
    contract: "children is the message; it is announced as an alert.",
    example: () => <FormError>The daemon refused the project: a project with this name exists.</FormError>,
  },
  {
    name: "Field",
    when: "Every input on every form: a label, the control, then hints and errors. Never hand-roll a label.",
    contract: "label; hint and error take one node or a list (falsy entries are skipped); group renders a fieldset for several controls or OptionCards, else the label wraps the one control.",
    example: () => (
      <div style={{ display: "grid", gap: 24 }}>
        <Field label="Goal" hint="The coordinator plans against it."><TextArea rows={2} placeholder="What this Project should achieve." /></Field>
        <Field label="Repository" error="“not a repo” is not owner/name, a clone URL or a local path."><TextInput mono invalid defaultValue="not a repo" /></Field>
      </div>
    ),
  },
  {
    name: "FieldHint",
    when: "A line of help under a control when Field's hint prop does not fit, e.g. inside a custom group.",
    contract: "children is the text; wrap commands in span.mono.",
    example: () => <FieldHint>Pi is not installed: <span className="mono">npm install -g pi</span></FieldHint>,
  },
  {
    name: "FieldError",
    when: "A problem with one field, said as what is wrong and what fits.",
    contract: "children is the message.",
    example: () => <FieldError>Codex is not signed in.</FieldError>,
  },
  {
    name: "TextInput",
    when: "One line of text. Use mono for paths, URLs, branch names and ids.",
    contract: "Every prop is an input's; mono; invalid marks it red (and sets aria-invalid).",
    example: () => <div style={{ display: "grid", gap: 8 }}><TextInput placeholder="Parser rewrite" /><TextInput mono placeholder="~/work/parser" /></div>,
  },
  {
    name: "TextArea",
    when: "A sentence or more of text: a goal, a note, an answer.",
    contract: "Every prop is a textarea's; mono; invalid. Resizes vertically only.",
    example: () => <TextArea rows={3} placeholder="What this Project should achieve, in a sentence or two." />,
  },
  {
    name: "Select",
    when: "Pick one of a list, or of more than four choices. Same height and border as TextInput.",
    contract: "value and onValueChange (an option may have value \"\"); children are plain <option>s; disabled; invalid; aria-label when the Field's label is not enough. A Radix Select underneath: its list is drawn in our colours and keyboard and screen readers work as a native one. person marks the trigger and the option list when either names a person, so clicks send no element text.",
    example: () => <SelectExample />,
  },
  {
    name: "ControlRow",
    when: "Several controls that make one setting, side by side: harness, model, effort.",
    contract: "children share the row equally; put it in a Field with group.",
    example: () => (
      <ControlRow>
        <Select value="claude" onValueChange={() => {}} aria-label="Harness"><option value="claude">Claude Code 2.1.0</option></Select>
        <TextInput placeholder="Model (optional)" aria-label="Model" />
        <SelectExample />
      </ControlRow>
    ),
  },
  {
    name: "OptionCards",
    when: "Pick one of two to four choices that each need a sentence to explain. More than four: Select.",
    contract: "name, value, onChange, options of { value, label, description }. Radio buttons underneath, so arrow keys move between them.",
    example: () => <OptionCardsExample />,
  },
  {
    name: "FolderPicker",
    when: "Any folder on disk: a workspace, a local repository. Never a plain text box for a path.",
    contract: "value, onChange, title (the dialog's), label. Opens the system folder dialog in the desktop app when the daemon runs on this machine; otherwise falls back to typing the path, and says why.",
    example: () => <FolderPickerExample />,
  },
  {
    name: "QuarkLoader",
    when: "Any wait long enough to notice: a Cluster waking, a resume. The same art as the gateway's waking page, so waiting looks one way everywhere.",
    contract: "title; lines (cycled every few seconds, the last one stays); note; compact for a screen's empty state; overlay to cover the window.",
    example: () => <QuarkLoader title="Waking Quark" lines={WAKING_LINES} note="Nothing is lost while Quark sleeps." />,
  },
  {
    name: "WaitingForQuark",
    when: "A screen's empty state before the daemon or Cluster answers. Never a bare \"Waiting…\" line.",
    contract: "cluster: whether it's a Quark Cluster, which words it.",
    example: () => <WaitingForQuark cluster />,
  },
  {
    name: "AttachButton",
    when: "Beside a prompt box whose message goes to an agent, so files can be attached as well as pasted or dropped.",
    contract: "onFiles(files) with what was picked (any type, several at once); disabled; label (default Attach files).",
    example: () => <AttachmentsExample />,
  },
  {
    name: "AttachmentList",
    when: "Above a prompt box's text: the files that go with the message. useAttachments (src/attachments.ts) uploads them and supplies the props.",
    contract: "items of { path, name, bytes, image, preview? }, uploading count, error, onRemove(path). Image chips with a preview open ImagePreview; renders nothing when empty.",
    example: () => <AttachmentsExample />,
  },
  {
    name: "ImagePreview",
    when: "Looking closely at an image: clicking a thumbnail opens it full screen. Before and after go in one preview so arrow keys flip between them.",
    contract: "images of { src, label, alt }, initial index, title, open, onOpenChange. Wheel or pinch zooms about the cursor, drag pans, double-click toggles fit and 100%; + - 0 1 and arrows on the keyboard; Esc closes.",
    example: () => <ImagePreviewExample />,
  },
  {
    name: "Disclosure",
    when: "Fields most people leave alone, folded under a summary such as Advanced.",
    contract: "summary; children are Fields; defaultOpen.",
    example: () => (
      <Disclosure summary="Advanced" defaultOpen>
        <Field label="Workspace path" hint="Leave empty to create a new workspace."><TextInput mono placeholder="~/work/parser" /></Field>
      </Disclosure>
    ),
  },
  {
    name: "CoordinatorMark",
    when: "Stand for a project's coordinator wherever workers have a status dot.",
    contract: "size in px (22 by default).",
    example: () => <CoordinatorMark />,
  },
  {
    name: "DecisionCard",
    when: "Show a decision wherever it comes up: inline in a conversation, full in the Decisions tab, compact on a phone.",
    contract: "d is the decision; size inline (one tap answers with an option) | full (options with consequences, why, standing rule; the log entry once answered) | phone (first two options). onAnswered gets the answered decision, already in the store.",
    example: () => (
      <div style={{ display: "grid", gap: 16, minWidth: 0 }}>
        <DecisionCard d={SAMPLE} size="inline" />
        <div style={{ maxWidth: 360 }}><DecisionCard d={SAMPLE} size="phone" /></div>
        <DecisionCard d={SAMPLE} size="full" />
      </div>
    ),
  },
  {
    name: "DecisionEvidence",
    when: "Beside a full decision card: the asker's evidence, what waits on the answer, and earlier calls like it.",
    contract: "d is the decision; links open in a new window, workers and decisions in the app.",
    example: () => <div style={{ maxWidth: 340 }}><DecisionEvidence d={SAMPLE} /></div>,
  },
  {
    name: "StatePill",
    when: "Say the state of anything that waits, runs or finishes (a side chat, a brief, a queued message) in one vocabulary that reads without color.",
    contract: "state: busy (dot, pulses) | needs (diamond) | done (ring) | queued (dashed ring) | failed (square) | idle (flat dot); label says it more exactly in the same state (Delivered, Held 12:40). Text keeps the normal color; border and shape carry the tone.",
    example: () => <div className="cat-inline" style={{ flexWrap: "wrap" }}>
      {(["busy", "needs", "warn", "done", "queued", "failed", "idle"] as const).map((s) => <StatePill key={s} state={s} />)}
      <StatePill state="done" label="Delivered" />
    </div>,
  },
  {
    name: "StateShape",
    when: "The StatePill's shape alone, in a row too tight for the word (a tab, a step). Say the state in words nearby.",
    contract: "state as for StatePill; decorative (aria-hidden).",
    example: () => <div className="cat-inline">{(["busy", "needs", "done", "queued", "failed", "idle"] as const).map((s) => <StateShape key={s} state={s} />)}</div>,
  },
  {
    name: "StepRow",
    when: "One step on a rail: what happened, in the past tense, with its state's shape and when. Stack them in a Trail.",
    contract: "state (StatePill vocabulary); title; detail; when. Renders an li: put it in a Trail or an ol.",
    example: () => <ol style={{ listStyle: "none", margin: 0, paddingLeft: 20 }}><StepRow state="done" title="Delivered to the coordinator" when="2m" /></ol>,
  },
  {
    name: "Trail",
    when: "What happened to something after it left you, step by step: a brief's trail from the coordinator, a worker's plan steps, a queued steer.",
    contract: "label (small caps heading); steps: { state, title, detail?, when? }[]. Renders nothing without steps.",
    example: () => <Trail label="From the coordinator" steps={[
      { state: "done", title: "Delivered to the coordinator", when: "4m" },
      { state: "done", title: "Started a worker on the export fix", when: "3m" },
      { state: "busy", title: "Worker is fixing it", when: "now" },
    ]} />,
  },
  {
    name: "Cite",
    when: "A numbered mark in an answer pointing at one of its sources. In agent markdown, BeadMarkdown's cites draws [n] as these.",
    contract: "n; href opens the source when it is one of Quark's objects or a web page.",
    example: () => <p style={{ margin: 0 }}>Safari drops the click<Cite n={1} /> since the 6.1 update<Cite n={2} href="#/catalogue" />.</p>,
  },
  {
    name: "CitedAnswer",
    when: "A side chat's reply, or any agent answer that should show what it read: numbered sources, cite marks in the text, follow-up questions to tap.",
    contract: "author, when; sources: { title, meta?, href? }[] numbered from 1; children is the body (BeadMarkdown with cites={sources.length}); followUps are questions, not actions; after holds SuggestionCards.",
    example: () => <CitedAnswer author="Side chat" when="2m" sources={[{ title: "Fix the Safari export button", meta: "worker" }, { title: "D-14", meta: "decision" }]}
      followUps={["Since when?", "Who else is affected?"]}
      after={<SuggestionCard actions={<Button kind="primary">Send to coordinator</Button>}>Ask the coordinator to retry the export worker on Safari 18.</SuggestionCard>}>
      <BeadMarkdown project="catalogue" text="The worker stalled on the Safari test [1]; D-14 already says to keep Safari support [2]." cites={2} />
    </CitedAnswer>,
  },
  {
    name: "SuggestionCard",
    when: "Something an agent proposes doing, with the buttons that do it. A side chat never acts on its own; every change it wants is one of these.",
    contract: "label (Suggested); children says the action in one sentence; actions are buttons named for what they do, at most one primary.",
    example: () => <SuggestionCard actions={<><Button kind="primary">Answer decision</Button><Button kind="quiet">Not now</Button></>}>Answer D-14 with "Switch now".</SuggestionCard>,
  },
  {
    name: "BriefCard",
    when: "A side chat's hand-off to the coordinator: draft (editable, in the side chat) or sent (read-only, in the side chat and the coordinator's conversation). Never the transcript.",
    contract: "pending while the side chat writes it (heading, note); draft with editable ask/because/open fields, and how it is sent (intent do | context | remember | decide, a Select) beside Send in actions, never tabs: the content is the same for each; sent: ask, because (string[]), open, from, state ({ state, label }), children (its Trail), actions.",
    example: () => <div className="cat-inline" style={{ flexDirection: "column", alignItems: "stretch", maxWidth: 520 }}>
      <BriefCard intent="do" ask="Fix the Safari export button" because={["Safari 18 drops the click", "The worker stalled on its test"]} open="Whether Firefox is affected"
        from="Side chat: Why does export fail?" state={{ state: "done", label: "Delivered" }}>
        <Trail label="From the coordinator" steps={[{ state: "done", title: "Started a worker on it", when: "1m" }]} />
      </BriefCard>
    </div>,
  },
  {
    name: "QueuedNote",
    when: "A message waiting for its recipient: a brief or message for a busy coordinator, a steer waiting for a worker's next tool boundary.",
    contract: "state queued | sending | delivered | failed; note says what it waits for; onSendNow, onEdit, onCancel show while queued (Retry when failed).",
    example: () => <QueuedNote note="Waits for the coordinator to finish its turn" onSendNow={() => undefined} onEdit={() => undefined} onCancel={() => undefined}>Fix the Safari export button</QueuedNote>,
  },
  {
    name: "ChatRow",
    when: "One side chat in a list (the Chats panel tab, search results).",
    contract: "anchor kind (decision, issue, pull-request, worker, artifact; none for standalone) picks the mark; title; last line; when; unread (a labelled diamond); selected; href.",
    example: () => <div style={{ maxWidth: 420 }}>
      <ChatRow anchor="decision" title="Should we switch slice 2 now?" last="It agreed on all 212 dispatches." when="3m" unread href="#/catalogue" />
      <ChatRow title="How do pools pick accounts?" last="By pool, then quota left." when="1h" href="#/catalogue" />
    </div>,
  },
  {
    name: "DiscussButton",
    when: "On a decision, issue, pull request, worker or artifact: start a side chat about it, or open the latest one. It replaces every \"Ask the coordinator\" box outside the Agents tab.",
    contract: "count of side chats about it (shown as a chip); label (Discuss); onClick. The Discuss wrapper in components/sidechat counts and opens them.",
    example: () => <div className="cat-inline"><DiscussButton /><DiscussButton count={2} /></div>,
  },
  {
    name: "Popover",
    when: "A small editor or picker anchored to the thing it edits, such as a candidate chip. For a list of actions, use Menu.",
    contract: "trigger (one element that forwards its ref, such as CandidateChip), open and onOpenChange (optional, controlled), label names the dialog, width (360), align. Escape and a click outside close it; focus returns to the trigger.",
    example: () => <Popover label="Example popover" trigger={<CandidateChip mark={<CoordinatorMark size={14} />} text="Open the editor" />}><p className="text-s text-dim">Anything that edits the trigger's value goes here.</p></Popover>,
  },
  {
    name: "CandidateChip",
    when: "One dispatch candidate (harness, model, effort) shown as a value, not as controls. Clicking it opens its editor.",
    contract: "mark, text (the model or harness), mono for a model id, effort, tags (FloorTag, an account), quotaLeft (0-100, shows a bar), problem (red mark and its reason), open, chosen. Long models truncate with the full text on hover.",
    example: () => (
      <div className="cat-inline">
        <CandidateChip mark={<CoordinatorMark size={14} />} text="claude-sonnet-5.5" mono effort="high" tags={[<FloorTag key="f" percent={5} />]} />
        <CandidateChip mark={<CoordinatorMark size={14} />} text="codex" quotaLeft={62} />
        <CandidateChip mark={<CoordinatorMark size={14} />} text="kiro" problem="No enabled account" />
      </div>
    ),
  },
  {
    name: "CandidateSet",
    when: "The candidates of one dispatch rule: a chain when the rule tries them in order, a pool when it takes whichever has the most quota left.",
    contract: "mode (ordered draws chevrons between items; pool draws a dashed box and says order doesn't matter), items (CandidateChips), add (the add button), label.",
    example: () => (
      <div className="flex flex-col gap-2">
        <CandidateSet mode="ordered" label="In order" items={[<CandidateChip key="a" mark={<CoordinatorMark size={14} />} text="opus" mono />, <CandidateChip key="b" mark={<CoordinatorMark size={14} />} text="codex" />]} />
        <CandidateSet mode="pool" label="By quota" items={[<CandidateChip key="a" mark={<CoordinatorMark size={14} />} text="claude-code" quotaLeft={40} />, <CandidateChip key="b" mark={<CoordinatorMark size={14} />} text="codex" quotaLeft={85} />]} />
      </div>
    ),
  },
  {
    name: "FloorTag",
    when: "Inside a CandidateChip, say that the candidate is skipped below a quota floor.",
    contract: "percent: the floor. Shows a small gauge and the percent.",
    example: () => <FloorTag percent={10} />,
  },
  {
    name: "CandidateEditor",
    when: "Edit one dispatch candidate inside a Popover: harness tiles, model, effort, account and quota floor, each on one labelled line.",
    contract: "label (prefix for every control's name), title, harnesses (tiles) + harness + onHarness, model (a ModelPicker or a note), efforts + effort + onEffort (null = default), pools + pool + onPool, floor + scopes + onFloor (null = off), noQuota + onNoQuota (mark a candidate as having no quota to check), warning (why dispatch can never choose it, with the fix), issues, onMove (earlier/later, ordered rules only), onRemove.",
    example: () => <CandidateEditorExample />,
  },
  {
    name: "ModelPicker",
    when: "Pick a model from the ones a harness is known to take, or type any other id under Other.",
    contract: "value (\"\" = harness default), onChange, choices ({ id, note? }), label, placeholder, loading, error (the list failed; Other still works). A value not in choices shows as custom.",
    example: () => <ModelPickerExample />,
  },
  {
    name: "Dialog",
    when: "Ask a question that must be answered before anything else: removing a person, deleting an org, a short form such as Create an org. Use it instead of window.confirm and window.prompt, always.",
    contract: "open, onOpenChange; title is the question and names the thing; children is one sentence (or the fields, with form); consequences lists what follows; keep and action are the two buttons in words (Keep Leo, Remove Leo), never OK, Yes or No; danger for removal; typeToConfirm makes the name be typed first; onAction may return a promise: the dialog shows running, closes when it resolves and stays open with the reason when it throws. person marks the form when the title or body names a person, so clicks send no element text.",
    example: () => <DialogExample />,
  },
  {
    name: "Spinner",
    when: "Show that one button or field is working, beside words that say what it is doing. For a whole page that is loading, use QuarkLoader.",
    contract: "label names it when no words stand beside it. Still under reduced motion.",
    example: () => <span className="inline-flex items-center gap-2 text-s text-dim"><Spinner />Checking</span>,
  },
  {
    name: "Banner",
    when: "Say something that is true about the page for as long as it is true: a runtime can't wake, a licence changed, GitHub is connected. For 'saved' after an action, toast instead.",
    contract: "tone (danger, info, ok, neutral) sets the border and shape; title is the fact in bold; children is the reason in one sentence; action is one button. Not dismissible: remove it when its cause is gone. Danger is announced at once.",
    example: () => (
      <div className="flex flex-col gap-2" style={{ width: "100%", maxWidth: 560 }}>
        <Banner tone="danger" title="Leo Marsh's runtime can't wake." action={<Button>See usage</Button>}>No room on the cluster.</Banner>
        <Banner tone="warn" title="Engine has done work since.">It stays in the archived Engine.</Banner>
        <Banner tone="info" title="IBM changed the Bob license." action={<Button>Review license</Button>}>Accept it to keep Bob on.</Banner>
        <Banner tone="ok" title="GitHub is connected.">12 repositories are available.</Banner>
      </div>
    ),
  },
  {
    name: "ToastProvider",
    when: "Confirm an action that saved at once (a switch, a role change, a rename, a copy), with Undo where it can be put back. Success only.",
    contract: "Wrap the app once; viewportClassName places the corner. Inside, const toast = useToast(); toast(message, { undo }). One shows at a time for five seconds, paused while pointed at or focused.",
    example: () => <ToastProvider><ToastExample /></ToastProvider>,
  },
  {
    name: "PersonMark",
    when: "Beside a person's full name, everywhere: tables, menus, the nav's foot. It is their GitHub avatar.",
    contract: "name (for the initials shown while the picture loads or if it fails); avatarUrl from sign-in, or login; size 18, 24 or 40; label only when no name stands beside it.",
    example: () => (
      <div className="flex items-center gap-3 text-control">
        <PersonMark name="Matt Sanchez" login="mattsanchez" size={40} />
        <PersonMark name="Matt Sanchez" login="mattsanchez" />
        <PersonMark name="Sam Rivera" />
        <PersonMark name="Sam Rivera" size={18} />
      </div>
    ),
  },
  {
    name: "ProductMark",
    when: "Say which product this is: once per screen at the top of the nav, and inside a control that opens Quark. Never as an org's or a person's picture, and never recoloured to show a state.",
    contract: "size (under 24 it is the small drawing); name (the words beside it: Quark Cloud in the console, Quark in the app); plain to take the surrounding text colour on a filled button; label only when no word stands beside it.",
    example: () => (
      <div className="flex flex-wrap items-center gap-5 text-control">
        <ProductMark name="Quark Cloud" />
        <ProductMark size={16} label="Quark" />
        <ProductMark size={32} label="Quark" />
        <Button kind="primary"><ProductMark size={16} plain />Open Quark</Button>
      </div>
    ),
  },
  {
    name: "AgentRow",
    when: "List a coding agent: on the org's Agents page, in a person's own agents, and in the app's Your agents. One row per agent, in a bordered list.",
    contract: "harness (its id; the vendor's mark and name come from it), status (one line that says how it is connected, never any part of a key). mode admin: on, onToggle, methods and onMethodChange (the last checked method can't be unchecked; an unavailable one is disabled with its reason). mode person: state none, connected, broken, or here (it works, but the sign-in is kept only in this runtime: the button saves it to the person's account), onConnect, onDisconnect. mode coming: dimmed with a badge.",
    example: () => <AgentRowExample />,
  },
  {
    name: "SetupList",
    when: "Lead someone through first-time setup in a fixed order, on Home. It leaves the page when every required step is done.",
    contract: "steps in order: id, title, detail, state (done, current, todo), href (a done step links to its page), action (the current step's primary button, or Skip). Shows 'n of m done' and a bar.",
    example: () => (
      <div style={{ width: "100%", maxWidth: 560 }}>
        <SetupList steps={[
          { id: "org", title: "Create your org", detail: "Acme Robotics · you are the owner", state: "done", href: "#/catalogue" },
          { id: "github", title: "Connect GitHub", detail: "Projects clone and open pull requests through the Quark GitHub App.", state: "current", action: <Button kind="primary">Connect GitHub</Button> },
          { id: "agents", title: "Allow agents", detail: "Choose which coding agents people may use.", state: "todo" },
          { id: "invite", title: "Invite people", detail: "Optional. You can do this any time.", state: "todo", action: <Button kind="quiet">Skip</Button> },
        ]} />
      </div>
    ),
  },
  {
    name: "SecretField",
    when: "Paste an API key or token. The only field for secrets.",
    contract: "value, onChange; label names what is pasted; state idle, checking, ok or error; error says what to do. Always masked with no reveal; never fill it from the server.",
    example: () => <SecretFieldExample />,
  },
  {
    name: "CopyField",
    when: "Hand over a value to copy, such as an invitation link.",
    contract: "value (copied whole), label, max characters shown (the middle is cut), onCopied. The button says Copied for two seconds. Always ph-no-capture; hoverTitle shows the whole value on hover, only for a plain value.",
    example: () => <div style={{ width: "100%", maxWidth: 360 }}><CopyField label="Invitation link" value="https://quark.example/join/7Hq2mT4vK9pLx2Wc8nRbZ1x9" /></div>,
  },
  {
    name: "SecretBox",
    when: "Wrap anything that shows or takes a value shown once: a secret, a one-time link, a sign-in code, a QR code for one.",
    contract: "children only. Sets ph-no-capture on the wrapper, so click capture leaves its text, attributes and inner clicks out at both levels. Put no value in title or aria-label inside.",
    example: () => <SecretBox><div style={{ width: "100%", maxWidth: 360 }}><CopyField label="Invitation link" value="https://quark.example/join/7Hq2mT4vK9pLx2Wc8nRbZ1x9" /></div></SecretBox>,
  },
  {
    name: "TokenInput",
    when: "Take several short values in one box, such as the GitHub usernames and emails on an invitation.",
    contract: "value (the tokens), onChange, valid (a bad token is outlined and kept, so count only good ones), label, placeholder. Enter, comma or space ends a token; a pasted list is split; Backspace removes the last.",
    example: () => <TokenInputExample />,
  },
  {
    name: "RolePicker",
    when: "Choose a person's role in an org, when inviting or in a form. In a table row, use a Menu with the same ROLES.",
    contract: "value, onChange; canGrantOwner shows the Owner card (owners only). The role words live in ROLES.",
    example: () => <RolePickerExample />,
  },
  {
    name: "StatTile",
    when: "Show one figure at the top of a page: Usage, or the instance Overview (nodes, CPU, memory, disk).",
    contract: "label, value, context (one line that compares it to something); level warn or crit outlines a tile for something that can run out; children (a Meter) go under. Never a made-up health number.",
    example: () => <div style={{ width: "100%", maxWidth: 220 }}><StatTile label="Runtime hours" value="412 h" context="12% more than November" /></div>,
  },
  {
    name: "UsageBar",
    when: "Compare rows by amount in a usage table: hours per person or per project.",
    contract: "used and max (the largest row) in one unit; value is the amount in words; label names it for screen readers. One colour: usage is not a state.",
    example: () => (
      <div className="flex flex-col gap-2" style={{ width: "100%", maxWidth: 280 }}>
        <UsageBar used={148} max={148} value="148 h" label="Runtime hours, Sam Rivera" />
        <UsageBar used={16} max={148} value="16 h" label="Runtime hours, Leo Marsh" />
      </div>
    ),
  },
  {
    name: "EmptyState",
    when: "A list has nothing in it yet. A list filtered to nothing says so and offers Clear filters instead.",
    contract: "title says what is missing; children is one line on what makes it appear; action is one button that does it.",
    example: () => <EmptyState title="No projects yet" action={<Button>Open Quark</Button>}>Projects are created in Quark. Yours will show here with their state.</EmptyState>,
  },
  {
    name: "Drawer",
    when: "Show the detail of one row of a list (a project, a person, a runtime) without leaving the list. For a question that must be answered, use Dialog.",
    contract: "open, onOpenChange; title is the row's name and kicker its kind; children is the detail; footer holds actions that stay at the bottom; width (440). Escape, Close or a click outside closes it and focus returns to what opened it.",
    example: () => <DrawerExample />,
  },
  {
    name: "Facts",
    when: "List what is known about one thing as label and value pairs, in a Drawer.",
    contract: "rows of [label, value]; a value may be any element (a pill, a person).",
    example: () => <div style={{ width: "100%", maxWidth: 360 }}><Facts rows={[["Owner", "Leo Marsh"], ["Repositories", "acme-robotics/label-printer"], ["Created", "Dec 9, 2026"]]} /></div>,
  },
  {
    name: "Meter",
    when: "How full something is that can run out: a node's CPU, memory or disk, a worker's memory against its limit. For amounts to compare (hours), use UsageBar.",
    contract: "percent (0 to 100, or null for not known); label for screen readers; warnAt 80 and critAt 90 by default. Yellow then red, and the percent is always written beside it.",
    example: () => (
      <div className="flex flex-col gap-2" style={{ width: "100%", maxWidth: 280 }}>
        <Meter percent={41} label="CPU, node-a1" />
        <Meter percent={84} label="Memory, node-a1" />
        <Meter percent={93} label="Disk, node-a1" />
        <Meter percent={null} label="Disk, node-b2" />
      </div>
    ),
  },
  {
    name: "ScopeMark",
    when: "Mark where the console is pointed: an org (its initials) or the whole Quark Cloud Platform (the server tile), in the switcher and its menu.",
    contract: "org (the org's name); leave it out for the Quark Cloud Platform. size in px, 26 by default. Decorative: the name goes beside it.",
    example: () => <div className="flex items-center gap-3"><ScopeMark org="Acme Robotics" /><span>Acme Robotics</span><ScopeMark /><span>Quark Cloud Platform</span></div>,
  },
  {
    name: "ScopeStrip",
    when: "Over every instance admin page, so nobody mistakes a platform-wide change for an org setting.",
    contract: "host (this Quark Cloud's address); children replace the default sentence.",
    example: () => <div style={{ width: "100%" }}><ScopeStrip host="cloud.acme.dev" /></div>,
  },
  {
    name: "AlarmRow",
    when: "One alarm in the instance admin's list: needs you, repairing by itself, watching, or repaired.",
    contract: "state (needs, busy, warn, done); title as a sentence; where (org › person · host); note (who was told, or when it comes to you); since; onOpen makes the row a button that opens its detail.",
    example: () => (
      <div className="flex flex-col overflow-hidden rounded-l border border-line" style={{ width: "100%", maxWidth: 640 }}>
        <AlarmRow state="needs" title="AWS won't start more nodes: instance quota reached" where="Quark Cluster · us-west-2" since="for 25m" onOpen={() => {}} />
        <AlarmRow state="busy" title="worker-host-1 stuck going to sleep: replacing it" where="Northwind › Sam Rivera" note="Sam sees: Restarting 2 agents. No work lost." since="for 4m" onOpen={() => {}} />
        <AlarmRow state="done" title="worker-host-1 crashed (out of memory)" where="Acme Robotics › Dana Okafor · 4 tasks restored" since="Yesterday 20:24" />
      </div>
    ),
  },
  {
    name: "StackBar",
    when: "Show what uses a whole (a node's memory), one segment each, coloured by group (org). Add a legend.",
    contract: "segments [{label, percent, group, detail}]; label for screen readers. Grey is what is left. Labels show only where they fit; detail is the tooltip.",
    example: () => <div style={{ width: "100%", maxWidth: 320 }}><StackBar label="Memory on node-a1" segments={[{ label: "Dana", percent: 32, group: 0 }, { label: "Lee", percent: 22, group: 0 }, { label: "Ines", percent: 18, group: 2 }]} /></div>,
  },
  {
    name: "NodeCard",
    when: "One node in the fleet view's By node layout: what it holds and how full it is.",
    contract: "name, sub (type · zone), state (a StatePill), segments (StackBar), memory, cpu, disk (percents), chips (GroupChips), note, warn outlines it, onOpen opens its drawer.",
    example: () => (
      <div style={{ width: "100%", maxWidth: 380 }}>
        <NodeCard name="node-a1" sub="r8g.4xlarge · us-west-2a" state={<StatePill state="warn" label="Memory pressure" />} warn memory={91} cpu={38} disk={58}
          segments={[{ label: "Dana", percent: 32, group: 0 }, { label: "Lee", percent: 22, group: 0 }, { label: "Ines", percent: 18, group: 2 }, { label: "Kai", percent: 19, group: 0 }]}
          chips={<><GroupChip group={0}>Dana Okafor: runtime + 2 hosts</GroupChip><GroupChip group={2}>Ines Moreau: runtime</GroupChip></>}
          note="The next wake that needs over 3 GiB goes to another node." onOpen={() => {}} />
      </div>
    ),
  },
  {
    name: "GroupChip",
    when: "Name one thing on a node, with its group's (org's) colour, under a StackBar.",
    contract: "group (index into GROUP_FILL); children, the text, truncated at 240px.",
    example: () => <div className="flex gap-1.5"><GroupChip group={0}>Dana Okafor: runtime</GroupChip><GroupChip group={1}>Sam Rivera: worker-host-1</GroupChip></div>,
  },
  {
    name: "TreeCell",
    when: "The first cell of a row in a nested table: org › runtime › worker host › worker in the fleet view.",
    contract: "depth (indent 22px a level); expanded (undefined: no children) with onToggle; name; sub; strong for top-level rows.",
    example: () => (
      <div className="flex flex-col gap-2" style={{ width: "100%", maxWidth: 360 }}>
        <TreeCell depth={0} expanded strong name="Acme Robotics" sub="12 people · 9 projects" onToggle={() => {}} />
        <TreeCell depth={1} expanded={false} name="Dana Okafor" sub="Arm firmware, Vision stack" onToggle={() => {}} />
        <TreeCell depth={2} name="worker-host-1" sub="4 workers · 24 GiB" />
      </div>
    ),
  },
  {
    name: "HostColumn",
    when: "One machine on a runtime's live map: the runtime itself or a worker host, with the agents on it.",
    contract: "index and rows place and size it (mapWidth, mapHeight); name, state (a StatePill), meta, cpu and memory (percents), heading over the chips, foot, look (awake, asleep, trouble), selected, onOpen; children, WorkerChips.",
    example: () => (
      <div className="relative isolate" style={{ width: mapWidth(1), height: mapHeight(1), maxWidth: "100%" }}>
        <HostColumn index={0} rows={1} name="w1" state={<StatePill state="done" label="Awake" />} meta="24 GiB · node-a1" cpu={58} memory={64} heading="Workers" foot="1 worker" onOpen={() => {}}>
          <WorkerChip row={0} name="Fix gripper torque" group={0} tone="busy" detail="Codex · working" />
        </HostColumn>
      </div>
    ),
  },
  {
    name: "WorkerChip",
    when: "One coordinator or worker in a HostColumn, with its project's colour.",
    contract: "row (its place), name, group (index into GROUP_FILL), tone and detail (harness and state in words), asks tints one that waits for a person, faded is for one that isn't running now.",
    example: () => (
      <div className="relative isolate" style={{ width: mapWidth(1), height: mapHeight(3), maxWidth: "100%" }}>
        <HostColumn index={0} rows={3} name="w2" state={<StatePill state="busy" label="Repairing" />} cpu={null} memory={null} heading="Workers" foot="3 workers" look="trouble">
          <WorkerChip row={0} name="Rewrite the docs navigation" group={1} tone="busy" detail="Kiro · working" />
          <WorkerChip row={1} name="Depth calibration" group={2} tone="needs-you" detail="Codex · needs a person" asks />
          <WorkerChip row={2} name="Encoder fuzzing" group={0} tone="idle" detail="Codex · stopped" faded />
        </HostColumn>
      </div>
    ),
  },
  {
    name: "MapLinks",
    when: "The lines on a runtime's map from each coordinator to its workers.",
    contract: "links [{from [column, row], to [column, row], group, dashed}]; columns and rows as the HostColumns have them. Decorative: put the same facts in words.",
    example: () => (
      <div className="relative isolate" style={{ width: mapWidth(2), height: mapHeight(1), maxWidth: "100%" }}>
        <HostColumn index={0} rows={1} name="Runtime" state={<StatePill state="done" label="Awake" />} cpu={12} memory={40} heading="Coordinators" foot="1 coordinator">
          <WorkerChip row={0} name="Arm firmware" group={0} tone="busy" detail="Codex · working" />
        </HostColumn>
        <HostColumn index={1} rows={1} name="w1" state={<StatePill state="done" label="Awake" />} cpu={58} memory={64} heading="Workers" foot="1 worker">
          <WorkerChip row={0} name="Fix gripper torque" group={0} tone="busy" detail="Codex · working" />
        </HostColumn>
        <MapLinks columns={2} rows={1} links={[{ from: [0, 0], to: [1, 0], group: 0 }]} />
      </div>
    ),
  },
  {
    name: "LineChart",
    when: "Percent over time for a few series (CPU, memory, disk) with the alarm line.",
    contract: "series [{label, color (a CSS variable), points (0 to 100, null for gaps)}]; label says what changed, for screen readers; threshold; from and to under the ends.",
    example: () => (
      <div style={{ width: "100%", maxWidth: 480 }}>
        <LineChart label="Memory climbed from 62% to 84% over 24 hours" threshold={90} from="24 hours ago" to="now"
          series={[{ label: "CPU", color: "var(--blue)", points: [22, 31, 40, 36, 52, 41, 46, 41] }, { label: "Memory", color: "var(--yellow)", points: [62, 66, 71, 78, 80, 82, 84, 84] }]} />
      </div>
    ),
  },
  {
    name: "Lane",
    when: "Group cards that share a state: the inbox's Needs you, Running, and Failed and done; a recap's lanes; the dispatch queue. For plain rows with columns, use a table.",
    contract: "state (its shape), title, count (a number, or words such as \"1 failed · 9 done\"), empty, framed (false inside a panel that has a border); children are LaneCards. Put lanes in a grid that wraps at 280px.",
    example: () => (
      <div className="grid w-full grid-cols-[repeat(auto-fit,minmax(240px,1fr))] items-start gap-3.5">
        <Lane state="needs" title="Needs you" count={1}><LaneCard state="needs" kind="Prompt" when="4m ago" title="Allow db:reset on the test database?" detail="seed-big-carts · read off its screen" actions={<><Button kind="primary">Allow</Button><Button>Decline</Button></>} /></Lane>
        <Lane state="busy" title="Running" count={0} empty="No worker is running." />
      </div>
    ),
  },
  {
    name: "LaneCard",
    when: "One thing in a Lane, settled where it stands: a decision, a prompt, a memory, a worker. A question that needs its evidence opens a DecisionCard instead.",
    contract: "state tints needs you, failed and warning only; kind is one or two words; project is a ProjectLabel when lanes mix projects; when, title (3 lines), detail (2 lines), href; actions with one primary at most; error; children go above the actions (a Trail of last steps).",
    example: () => (
      <div className="flex w-full flex-col gap-2" style={{ maxWidth: 360 }}>
        <LaneCard state="failed" kind="Failed" when="3h ago" title="Reindex Acme Search" detail="Codex · quota reached" actions={<Button>Try again</Button>} />
        <LaneCard state="done" kind="Merged" when="6h ago" title="#418 Batch cart price lookups" detail="Merged after checks passed" />
      </div>
    ),
  },
  {
    name: "EventSpark",
    when: "How much happened over a stretch of time, where the shape matters more than the numbers: a recap, the dispatch backlog. For values someone reads off, use LineChart.",
    contract: "bars [{n, state (needs, failed or warn: the most important thing in it), label (its tooltip)}]; label says the total for screen readers; from and to under the ends; threshold {at, label} draws a dashed line; height (48).",
    example: () => (
      <div className="w-full" style={{ maxWidth: 480 }}>
        <EventSpark label="31 events, 1 needed you, 1 failed" from="9:40 PM" to="7:55 AM"
          bars={[0, 1, 2, 1, 0, 3, 5, 2, 1, 0, 0, 1, 2, 4, 6, 3, 1, 0, 0, 1, 0, 0, 1, 3].map((n, i) => ({ n, state: i === 6 ? "needs" as const : i === 14 ? "failed" as const : undefined }))} />
      </div>
    ),
  },
  {
    name: "CostBar",
    when: "What a total is made of, step by step: a worker's turns, or the workers of a project. Down the rows it is a waterfall. For one amount against the largest, use UsageBar.",
    contract: "segments [{kind (its place in the CostKey), value, label (tooltip)}]; max is the whole; start is the sum of the steps before it, so each bar begins where the last one ended; value is the amount as shown; label says it for screen readers.",
    example: () => (
      <div className="flex w-full flex-col gap-2" style={{ maxWidth: 420 }}>
        <CostBar max={6} value="$3.90" label="The brief, $3.90" segments={[{ kind: 0, value: 1.9, label: "Output, $1.90" }, { kind: 1, value: 0.6, label: "New input, $0.60" }, { kind: 3, value: 1.4, label: "Cache reads, $1.40" }]} />
        <CostBar max={6} start={3.9} value="$2.10" label="Use the new parser, $2.10" segments={[{ kind: 0, value: 1.2, label: "Output, $1.20" }, { kind: 3, value: 0.9, label: "Cache reads, $0.90" }]} />
      </div>
    ),
  },
  {
    name: "CostKey",
    when: "Above the CostBars it explains: which colour is which kind, and what each came to.",
    contract: "kinds [{label, value}] in the order the bars' kind counts them, at most five.",
    example: () => <CostKey kinds={[{ label: "Output", value: "$3.10" }, { label: "New input", value: "$0.60" }, { label: "Cache writes", value: "$0" }, { label: "Cache reads", value: "$2.30" }]} />,
  },
  {
    name: "SlotTrack",
    when: "Who is running where: a row per account or host, a slot per worker. A row that takes no new worker is held, and its note says why. For how full something is, use Meter.",
    contract: "label, mark (a HarnessLogo), slots [{label, state, href}], free (only where a limit says how many), note, held.",
    example: () => (
      <div className="flex w-full flex-col gap-2" style={{ maxWidth: 480 }}>
        <SlotTrack label="Claude Code, Work" slots={[{ label: "Fix the parser, running", state: "busy" }, { label: "Cart totals, needs you", state: "needs" }]} free={2} note="2 of 4" />
        <SlotTrack label="Codex" held slots={[{ label: "Reindex, running", state: "busy" }]} note="Quota used up until 6:00 PM" />
      </div>
    ),
  },
];

function ToggleSample({ bare }: { bare?: boolean }) {
  const [on, setOn] = useState(true);
  if (bare) return <Toggle checked={on} onCheckedChange={setOn} label="Switch this setting" />;
  return <span className="cat-inline"><Toggle checked={on} onCheckedChange={setOn} label="Use this account" />{on ? "Enabled" : "Disabled"}</span>;
}

function FilterChipExample() {
  const [f, setF] = useState("all");
  const chips: [string, string, number][] = [["all", "All", 22], ["changed", "Changed", 5], ["attention", "Needs attention", 1]];
  return <div className="cat-inline" role="group" aria-label="Show">{chips.map(([id, label, n]) => <FilterChip key={id} label={label} count={n} selected={f === id} onClick={() => setF(id)} />)}</div>;
}

function SearchBoxExample() {
  const [q, setQ] = useState("");
  const all = [
    { id: "merging", kind: "Section", label: "Merging", detail: "How does work ship?" },
    { id: "merge-when-green", kind: "Setting", label: "Merge pull requests when checks pass", detail: "Merging" },
    { id: "away", kind: "Setting", label: "What reaches you while away or quiet", detail: "Notifications" },
  ];
  const shown = all.filter((x) => x.label.toLowerCase().includes(q.trim().toLowerCase()))
    .map((x) => ({ ...x, label: <Highlight text={x.label} query={q} /> }));
  return <div style={{ width: "100%", maxWidth: 420 }}><SearchBox value={q} onChange={setQ} label="Search settings" placeholder="Search settings" suggestions={shown} suggestionsLabel="Jump to" onPick={() => setQ("")} /></div>;
}

function SectionNavExample() {
  const [at, setAt] = useState("general");
  return (
    <div style={{ width: "100%", maxWidth: 240 }}>
      <SectionNav label="Example sections" current={at} onPick={setAt} items={[
        { id: "general", label: "General", icon: "id-card", href: "#/catalogue" },
        { id: "repositories", label: "Repositories", icon: "repository", href: "#/catalogue" },
        { id: "merging", label: "Merging", icon: "shield-check", href: "#/catalogue", marked: true, markLabel: "Has changed settings" },
        { id: "notifications", label: "Notifications", icon: "bell", href: "#/catalogue", count: 2 },
      ]} />
    </div>
  );
}

function ModelPickerExample() {
  const [m, setM] = useState("sonnet");
  return <div style={{ width: "100%", maxWidth: 280 }}><ModelPicker label="Example model" value={m} onChange={setM} choices={[{ id: "opus" }, { id: "sonnet", note: "default" }, { id: "haiku" }]} /></div>;
}

function CandidateEditorExample() {
  const [h, setH] = useState("claude-code");
  const [m, setM] = useState("");
  const [e, setE] = useState<string | null>(null);
  const [p, setP] = useState<string | null>(null);
  const [f, setF] = useState<{ scope: string; min_percent: number } | null>({ scope: "all_models", min_percent: 5 });
  return (
    <div style={{ width: "100%", maxWidth: 360 }} className="rounded-l border border-line bg-popover p-3">
      <CandidateEditor label="Example candidate" title="Candidate 1" harness={h} onHarness={setH}
        harnesses={[{ id: "claude-code", name: "Claude Code", mark: <CoordinatorMark size={14} /> }, { id: "codex", name: "Codex", mark: <CoordinatorMark size={14} /> }]}
        model={<ModelPicker label="Example candidate model" value={m} onChange={setM} choices={[{ id: "opus" }, { id: "sonnet" }]} />}
        efforts={["low", "medium", "high"]} effort={e} onEffort={setE} pools={["work", "personal"]} pool={p} onPool={setP}
        floor={f} scopes={[["all_models", "All models"], ["all_products", "All products"]]} onFloor={setF}
        noQuota={false} onNoQuota={() => {}} onRemove={() => {}} />
    </div>
  );
}

function DialogExample() {
  const [open, setOpen] = useState<"confirm" | "typed" | "form" | null>(null);
  const [name, setName] = useState("");
  const wait = () => new Promise<void>((r) => setTimeout(r, 900));
  return (
    <div className="flex flex-wrap gap-2">
      <Button onClick={() => setOpen("confirm")}>Remove a person…</Button>
      <Button onClick={() => setOpen("typed")}>Delete an org…</Button>
      <Button onClick={() => setOpen("form")}>Create an org…</Button>
      <Dialog open={open === "confirm"} onOpenChange={() => setOpen(null)} title="Remove Leo Marsh from Acme Robotics?" danger
        keep="Keep Leo" action="Remove Leo" running="Removing…" onAction={wait}
        consequences={["His 2 projects stop and are kept for 30 days.", "His agent connections stay with his own account."]}>
        Leo loses access now.
      </Dialog>
      <Dialog open={open === "typed"} onOpenChange={() => setOpen(null)} title="Delete Acme Robotics?" danger typeToConfirm="Acme Robotics"
        keep="Keep the org" action="Delete Acme Robotics" running="Deleting…" onAction={async () => { await wait(); throw new Error("This is only an example, so nothing was deleted."); }}>
        This deletes the org, its 7 projects and all 5 runtimes. It cannot be undone.
      </Dialog>
      <Dialog open={open === "form"} onOpenChange={() => setOpen(null)} title="Create an org" form canAct={name.trim().length > 0}
        keep="Cancel" action={name.trim() ? `Create ${name.trim()}` : "Create org"} running="Creating…" onAction={wait}>
        <Field label="Org name" hint="Shown to everyone you invite. You can change it later.">
          <TextInput value={name} onChange={(e) => setName(e.target.value)} />
        </Field>
      </Dialog>
    </div>
  );
}

function ToastExample() {
  const toast = useToast();
  return (
    <div className="flex gap-2">
      <Button onClick={() => toast("Org name saved")}>Save</Button>
      <Button onClick={() => toast("Sam Rivera is now an admin", { undo: () => toast("Sam Rivera is a member again") })}>Change a role</Button>
    </div>
  );
}

function AgentRowExample() {
  const [on, setOn] = useState(true);
  const [methods, setMethods] = useState({ subscription: true, api_key: false });
  const [state, setState] = useState<"none" | "connected" | "broken">("broken");
  return (
    <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" style={{ width: "100%", maxWidth: 640 }}>
      <AgentRow mode="admin" harness="claude-code" status="Anthropic · 4 of 5 people connected" on={on} onToggle={setOn}
        methods={[{ id: "subscription", label: "Subscription", checked: methods.subscription }, { id: "api_key", label: "API key", checked: methods.api_key }]}
        onMethodChange={(id, checked) => setMethods((m) => ({ ...m, [id]: checked }))} />
      <AgentRow mode="person" harness="kiro" testid="agent-row-example-person" state={state}
        status={state === "connected" ? "Connected with your API key · since Dec 12" : state === "broken" ? "AWS stopped accepting your key on Dec 14" : "Uses your own AWS API key"}
        onConnect={() => setState("connected")} onDisconnect={() => setState("none")} />
      <AgentRow mode="coming" harness="codex" status="OpenAI · Not on Quark Cloud yet" />
    </div>
  );
}

function SecretFieldExample() {
  const [v, setV] = useState("");
  const [state, setState] = useState<SecretState>("idle");
  const change = (next: string) => {
    setV(next);
    if (!next) return setState("idle");
    setState("checking");
    setTimeout(() => setState(next.length > 8 ? "ok" : "error"), 900);
  };
  return (
    <div className="flex flex-col gap-2" style={{ width: "100%", maxWidth: 360 }}>
      <SecretField label="Example key" value={v} onChange={change} state={state}
        error="Anthropic didn't accept this. It may have expired. Create a new one and paste it again." />
      {state === "ok" && <Button kind="quiet" onClick={() => change("")}>Start over</Button>}
    </div>
  );
}

function TokenInputExample() {
  const [v, setV] = useState(["@sam-rivera", "jo@acme.example", "leo@"]);
  return <div style={{ width: "100%", maxWidth: 420 }}><TokenInput label="People to invite" placeholder="GitHub usernames or emails" value={v} onChange={setV} valid={(t) => inviteeKind(t) !== null} /></div>;
}

function RolePickerExample() {
  const [r, setR] = useState<OrgRole>("member");
  return <div style={{ width: "100%", maxWidth: 420 }}><RolePicker value={r} onChange={setR} canGrantOwner /></div>;
}

function DrawerExample() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button onClick={() => setOpen(true)}>Open a project's detail</Button>
      <Drawer open={open} onOpenChange={setOpen} kicker="Project" title="Label printer" footer={<Button kind="danger">Delete project…</Button>}>
        <Banner tone="danger" title="Can't wake.">No room on the cluster.</Banner>
        <Facts rows={[["Owner", "Leo Marsh"], ["State", <StatePill key="s" state="failed" label="Can't wake" />], ["Last active", "Today, 2:14 PM"]]} />
      </Drawer>
    </>
  );
}
