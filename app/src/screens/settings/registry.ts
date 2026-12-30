// What a project's Settings holds: eight groups, each named in one word, in the order a project is set
// up (who it is, what it works on, what outside services it uses, who runs it, who gets each task, how
// work ships, how it reaches you, how it ends), and
// every setting in them with the words search matches. The page renders each setting by its id;
// this file is only the index, so the left list, search, suggestions and filters share one source.
import type { IconName } from "../../ui";

export type GroupId = "general" | "repositories" | "connections" | "coordinator" | "dispatch" | "merging" | "notifications" | "lifecycle";

export interface SettingsGroup {
  id: GroupId;
  label: string;
  /** The question the group answers, shown beside its heading. */
  question: string;
  icon: IconName;
  /** Other words for the group as a whole. */
  keywords: string;
}

export interface SettingDef {
  id: string;
  group: GroupId;
  /** Says what it does. */
  title: string;
  /** One line under the title. */
  help: string;
  /** Other words people search with: synonyms, old names, what it touches. */
  keywords: string;
  /** Changing it commits a file in the project repo, so it shows the "Commits to project repo" tag. */
  commits?: boolean;
  /** A whole editor rather than a row: in its group it fills the width; in search results it is a row
   *  with a button that opens the group. */
  wide?: boolean;
}

export const GROUPS: SettingsGroup[] = [
  { id: "general", label: "General", question: "What is it called and how does it show?", icon: "id-card", keywords: "identity name look appearance" },
  { id: "repositories", label: "Repositories", question: "What does it work on?", icon: "repository", keywords: "repo repos git code sources" },
  { id: "connections", label: "Connections", question: "What outside services does it use?", icon: "link", keywords: "connections integrations services issues tracker cloud aws accounts secrets keys tokens" },
  { id: "coordinator", label: "Coordinator", question: "Who runs it?", icon: "compass", keywords: "agent model harness context captain" },
  { id: "dispatch", label: "Dispatch", question: "Which agent gets each task?", icon: "fork", keywords: "workers routing assign rules" },
  { id: "merging", label: "Merging", question: "How does work ship?", icon: "shield-check", keywords: "verification merge merging ship gates checks pull request pr ci verify" },
  { id: "notifications", label: "Notifications", question: "When does it reach you, and what runs on its own?", icon: "bell", keywords: "notifications notify alerts away quiet triggers automation automations" },
  { id: "lifecycle", label: "Lifecycle", question: "How does it end?", icon: "archive", keywords: "lifecycle archive delete hide remove end" },
];

export const SETTINGS: SettingDef[] = [
  { id: "name", group: "general", title: "Name", help: "Only what you read changes; the workspace, issues and pull requests stay where they are.", keywords: "rename title" },
  { id: "icon", group: "general", title: "Icon and colour", help: "How the left list and headers show this project.", keywords: "glyph color colour appearance symbol" },
  { id: "persona", group: "general", title: "Persona", help: "Role names and labels the project reads with. It changes words, not what agents do.", keywords: "captain names labels voice nautical" },
  { id: "collections", group: "general", title: "Collections", help: "Headings the left list groups this project under.", keywords: "group folder left list sidebar" },
  { id: "program-office", group: "general", title: "Program office", help: "Make this project a team under a program office. The office sets the plan its teams follow and keeps the memory they share; its coordinator can message this one and hand it work.", keywords: "parent group team teams program office hierarchy children" },
  { id: "started", group: "general", title: "Accountable when created", help: "The values from when this Project was created: who was accountable then and what started it. Not the Project's owner now. “Confirmed by sign-in” means the person was proven by a sign-in; “not confirmed by a sign-in” means they were only declared.", keywords: "started by accountable owner created who asked person proof sign-in declared" },

  { id: "repositories", group: "repositories", title: "Repositories and folders", help: "Cloned into the project's workspace. A removed one is set aside, never deleted.", keywords: "repo repos git clone folder source add remove" },
  { id: "issue-tracking", group: "connections", title: "Issue tracking", help: "Where the project's issues live: built in, one GitHub repository, one Jira project, or one Linear team. Decisions and memory stay in Beads.", keywords: "github issues beads tracker external jira linear move migrate switch" },
  { id: "secrets", group: "connections", title: "Secrets", help: "Keys this project's tools read from a variable, such as HF_TOKEN. Each project keeps its own values; on Quark Cloud the agent never sees them.", keywords: "secret secrets token api key keys env environment variable vault hugging face hf_token credential", wide: true },
  { id: "cloud-account", group: "connections", title: "Cloud account", help: "The cloud account this project's agents work in, and their AWS region there. They get short-lived access through a role your org set up; no key is stored.", keywords: "aws amazon cloud account role region deploy infrastructure gcp azure" },

  { id: "agent", group: "coordinator", title: "Coordinator agent", help: "The harness, model, effort and account pool the coordinator runs with. Workers use it too unless dispatch picks another.", keywords: "model harness effort pool claude codex kiro bob pi account change agent" },
  { id: "compaction", group: "coordinator", title: "Compact the conversation automatically", help: "Quark asks the coordinator to wrap up and save what it learned, then replaces its conversation with a summary.", keywords: "compaction context window summary tokens threshold percent" },

  { id: "dispatch-rules", group: "dispatch", title: "Dispatch rules", help: "Tried in order; the first that matches a task picks its candidates.", keywords: "routing worker model assign tier candidates default test reset copy app-wide classifier quota floor", commits: true, wide: true },
  // Offered only when web search is offered (SettingsPage filters it in); no switch or key here.
  { id: "web-search", group: "dispatch", title: "Web search for OpenCode workers", help: "One setting for all Projects: whether OpenCode workers may search the web, through which provider, and with how many searches a day.", keywords: "web search search provider tavily exa opencode workers settings app-wide" },

  { id: "delivery", group: "merging", title: "Delivery", help: "Chosen when the project was created.", keywords: "gated direct pull request pr" },
  { id: "gates", group: "merging", title: "Verification gates", help: "What each source must pass before its pull request merges. The coordinator keeps them; ask it for a change.", keywords: "checks journeys tests ci verify project.yaml" },
  { id: "holdout", group: "merging", title: "Holdout tests", help: "Hidden tests under holdout/<source> that run before a pull request can merge.", keywords: "hidden tests verify holdout", commits: true },
  { id: "review-loop", group: "merging", title: "Review loop", help: "On each push to a worker's pull request, Quark runs the verification gates, has another agent review the change and one use the app, reports on the pull request and sends failures back to the worker, or asks you when they keep coming. Every push uses machine time and tokens.", keywords: "review reviewer findings verify verifier driver use app fix rounds draft push report comment status automatic escalate ask decision", commits: true },
  { id: "merge-when-green", group: "merging", title: "Merge pull requests when checks pass", help: "The coordinator merges this project's pull requests as soon as they are green.", keywords: "auto merge automerge merging standing approval green" },
  { id: "merge-cooldown", group: "merging", title: "Wait before merging by itself", help: "Minutes after a pull request leaves draft, with its head unchanged, before automatic merging may merge it. A named reviewer’s answer on the current head ends the wait early; your own merge is never held.", keywords: "cooldown wait draft merge delay reviewer codex thumbs up" },
  { id: "recheck-before-merge", group: "merging", title: "Re-check before a merge", help: "When main has moved on since a pull request was finished, whether Quark checks it again before merging it.", keywords: "recheck re-check merge main behind stale files changelog checks" },
  { id: "merge-targets", group: "merging", title: "Merge into the base branch", help: "Per repository: pull requests based on an integration or release branch merge there, not only into the default branch.", keywords: "merging branches release integration targets stacked" },

  { id: "away", group: "notifications", title: "What reaches you while away or quiet", help: "For each kind of event: wake the coordinator, tell you now, add it to the digest, or hold it for your return.", keywords: "notifications notify alerts afk quiet away posture policy digest interval" },
  { id: "trigger-rules", group: "notifications", title: "Trigger rules", help: "When an event, a time or a command check fires: wake the coordinator, leave it a note, steer a worker or run a command.", keywords: "cron schedule automation webhook when then rules" },

  { id: "hide", group: "lifecycle", title: "Hide from lists", help: "Leaves it out of the left list, All projects, decisions, the PR center and the palette. It keeps running.", keywords: "visibility hidden" },
  { id: "where-it-runs", group: "lifecycle", title: "Where this project runs", help: "Local, or your Cluster on Quark Cloud. Moving it sends its settings, issues, memory and decisions there and freezes this copy. Sign-ins stay here.", keywords: "move migrate cloud cluster local transfer export" },
  { id: "split", group: "lifecycle", title: "Split into teams", help: "Divide this project into teams that work under it. It stays where it runs; moving it is separate.", keywords: "split divide teams program office restructure refactor" },
  { id: "transfer", group: "lifecycle", title: "Hand work to another project", help: "Give chosen issues, memories, decisions or library files to a project that exists.", keywords: "transfer hand over give issues memories project restructure refactor" },
  { id: "merge", group: "lifecycle", title: "Merge into another project", help: "Give another project everything here, then archive this one.", keywords: "merge combine fold join project restructure refactor" },
  { id: "archive", group: "lifecycle", title: "Archive or delete", help: "Archive stops its coordinator and workers and keeps everything. Delete removes what Quark keeps for it.", keywords: "stop pause remove destroy delete archive" },
];

export const groupOf = (id: GroupId) => GROUPS.find((g) => g.id === id)!;
export const settingById = (id: string, settings = SETTINGS) => settings.find((s) => s.id === id);
export const isGroup = (id: string | undefined): id is GroupId => !!id && GROUPS.some((g) => g.id === id);

/** What the page knows about one setting's value, for the filters. */
export interface SettingState {
  /** Differs from what a new project starts with. */
  changed?: boolean;
  /** Something about it needs a look; the sentence says what. */
  attention?: string | null;
}

export type Filter = "all" | "changed" | "attention" | "commits";

export const FILTERS: { id: Filter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "changed", label: "Changed" },
  { id: "attention", label: "Needs attention" },
  { id: "commits", label: "Commits to project repo" },
];

const norm = (s: string) => s.trim().toLowerCase();

/** Whether a setting's title, help or keywords hold `query`. An empty query matches everything. */
export function matches(def: SettingDef, query: string): boolean {
  const q = norm(query);
  return !q || `${def.title} ${def.help} ${def.keywords}`.toLowerCase().includes(q);
}

export function passes(def: SettingDef, state: SettingState | undefined, filter: Filter): boolean {
  switch (filter) {
    case "all": return true;
    case "changed": return !!state?.changed;
    case "attention": return !!state?.attention;
    case "commits": return !!def.commits;
  }
}

/** The settings shown for a query and a filter, in group order. */
export function visible(query: string, filter: Filter, states: Record<string, SettingState>, settings = SETTINGS): SettingDef[] {
  return settings.filter((d) => matches(d, query) && passes(d, states[d.id], filter));
}

export type Suggestion = { kind: "group"; group: SettingsGroup } | { kind: "setting"; setting: SettingDef };

/** What the search box offers for `query`: groups whose name or words hold it, then settings, titles
 *  first. With no query, the settings people look for most, plus any that need attention. */
export function suggest(query: string, states: Record<string, SettingState>, settings = SETTINGS, limit = 6): Suggestion[] {
  const q = norm(query);
  if (!q) {
    const attention = settings.filter((d) => states[d.id]?.attention);
    const common = ["merge-when-green", "agent", "away", "dispatch-rules"]
      .map((id) => settingById(id, settings)).filter((d) => d !== undefined);
    return [...new Set([...attention, ...common])].slice(0, limit).map((setting) => ({ kind: "setting", setting }));
  }
  const groups = GROUPS.filter((g) => `${g.label} ${g.keywords}`.toLowerCase().includes(q));
  const inTitle = (d: SettingDef) => d.title.toLowerCase().includes(q);
  const matching = settings.filter((d) => matches(d, q)).sort((a, b) => Number(inTitle(b)) - Number(inTitle(a)));
  return [
    ...groups.map((group): Suggestion => ({ kind: "group", group })),
    ...matching.map((setting): Suggestion => ({ kind: "setting", setting })),
  ].slice(0, limit);
}
