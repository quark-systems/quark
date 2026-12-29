// Every screen of the app, with the element that proves it loaded. Shared by the
// long-text and person-mark checks so neither keeps its own list.
export const SCREENS: [string, string, string][] = [
  ["all projects", "#/", "[data-testid=project-card], main"],
  ["agents tab with an inline decision", "#/p/longtext", "[data-testid=decision-card]"],
  ["side chat with cited sources", "#/p/longtext/s/sc-long", "[data-testid=answer-sources]"],
  ["work board", "#/p/longtext/work", "main"],
  ["decisions log", "#/p/longtext/decisions/d-long", "[data-testid=decision-detail]"],
  ["decisions inbox", "#/inbox/d-long", "[data-testid=decision-detail]"],
  ["pull requests", "#/p/longtext/prs", "main"],
  ["one pull request", "#/pr/pr-long", "main"],
  ["issues", "#/p/longtext/issues/lt-1", "main"],
  ["memory", "#/p/longtext/memory", "main"],
  ["library", "#/p/longtext/library", "main"],
  ["overview", "#/p/longtext/overview", "main"],
  ["settings", "#/p/longtext/settings", "main"],
  ["attribution settings", "#/p/attribution/settings", "[data-testid=setting-started]"],
  ["attribution worker view", "#/t/attr-long-name", "[data-testid=attribution]"],
  ["dispatch rules", "#/p/longtext/settings/dispatch", "[data-testid=dispatch-candidate]"],
  ["split plan", "#/p/longtext/split", "[data-testid=split-items]"],
  ["hand-over plan", "#/p/longtext/transfer", "[data-testid=transfer-items]"],
  ["inbox", "#/inbox", "[data-testid=inbox-card]"],
  ["PR center", "#/prs", "main"],
  ["privacy", "#/privacy", "[data-testid=privacy]"],
  ["audit log", "#/audit-log", "[data-testid=audit-list]"],
  ["about", "#/about", "[data-testid=about]"],
  ["not found", "#/no-such-page", "[data-testid=not-found]"],
  ["connections", "#/connections", "[data-testid=connections]"],
  ["all projects library", "#/library", "main"],
];

// Screens that hold people but whose layout longText does not check yet, so
// the person-mark sweep visits them without longText growing. Format is the
// same as SCREENS: [name, hash, element that proves it loaded].
export const PEOPLE_SCREENS: [string, string, string][] = [
  ["accounts", "#/accounts", "main"],
  ["hosts", "#/hosts", "main"],
  ["dispatch defaults", "#/dispatch", "main"],
  ["decisions of all projects", "#/decisions", "main"],
  ["updates", "#/updates", "[data-testid=updates]"],
  ["setup", "#/setup", "main"],
  ["metrics", "#/p/longtext/metrics", "main"],
];
