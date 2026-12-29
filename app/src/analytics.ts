// Product analytics in the app, sent to PostHog only at the level the person chose in quarkd
// (docs/configuration/telemetry.md). Off: posthog-js is never started. Usage: autocapture with
// element text masked, heatmaps and exceptions. Content: the same with element text shown.
// Dead clicks, web vitals and surveys are off at both levels: the bundle that never loads
// external scripts (posthog-js/no-external) registers no code for them, so switching them on
// would send nothing. At both levels only allowlisted element attributes are sent.
// Session replay is off at both levels. Values shown once (a secret, a one-time link or a
// sign-in code) carry `ph-no-capture` and are left out of click capture.
//
// The bundle that never loads external scripts is used, so the app's CSP (script-src 'self')
// holds. Release builds set VITE_POSTHOG_KEY; on Quark Cloud the key it was deployed with comes from
// quarkd's status. With neither, nothing is sent and telemetry isn't shown.
import type { PostHog } from "posthog-js";
import type { TelemetryLevel, TelemetryStatus } from "./api";
import { observeActions } from "./api/client";
import { parseRoute, ROUTES } from "./nav";

const KEY: string | undefined = (import.meta.env.VITE_POSTHOG_KEY as string | undefined) || undefined;

/** The only element attributes a click event may carry, at both levels.
 *  Everything else posthog-js puts on an element — `id`, `name`, `for`,
 *  `href`, `value`, `aria-label` and the other text-bearing `aria-*`, every
 *  `data-*`, `class`, and anything added later — is left out. Values are
 *  checked too: a value that is not a known enum, a known standard value
 *  or a number is left out with it. */
const ALLOWED_ATTRIBUTES = new Set([
  "type", "role", "disabled", "checked", "selected", "hidden", "open", "contenteditable", "reversed",
  "tabindex", "dir", "spellcheck", "autocomplete", "autocapitalize", "start", "target", "rel",
  "aria-hidden", "aria-busy", "aria-disabled", "aria-readonly", "aria-checked", "aria-pressed",
  "aria-selected", "aria-expanded", "aria-invalid", "aria-live", "aria-autocomplete", "aria-haspopup",
  "aria-orientation", "aria-current", "aria-sort", "aria-level", "aria-valuenow", "aria-valuemin", "aria-valuemax",
]);

/** Attributes held back where posthog-js builds the element (its ignorelist,
 *  for autocapture). This is only the first gate: `data-*` cannot be listed,
 *  so the allowlist in `sanitizeEvent` decides what is actually sent. */
const ELEMENT_ATTRIBUTE_IGNORELIST = [
  "id", "name", "for", "href", "value", "placeholder", "alt", "src", "title", "class", "lang",
  "aria-label", "aria-labelledby", "aria-describedby", "aria-controls", "aria-valuetext", "aria-activedescendant",
  "data-testid", "data-value", "data-name", "data-id", "data-key", "data-path", "data-command",
  "data-project", "data-account", "data-bead", "data-host", "data-level", "data-state", "data-status",
  "data-kind", "data-harness", "data-mode", "data-live", "data-tone", "data-seq", "data-n", "data-muted",
  "data-held", "data-focused", "data-fit-title", "data-dot", "data-layout", "data-bad", "data-on",
];

const ENUM_VALUES: Record<string, readonly string[]> = {
  "aria-hidden": ["true", "false"], "aria-busy": ["true", "false"], "aria-disabled": ["true", "false"],
  "aria-readonly": ["true", "false"], "aria-checked": ["true", "false", "mixed"],
  "aria-pressed": ["true", "false", "mixed"], "aria-selected": ["true", "false"],
  "aria-expanded": ["true", "false"], "aria-invalid": ["true", "false", "grammar", "spelling"],
  "aria-live": ["off", "polite", "assertive"],
  "aria-autocomplete": ["none", "inline", "list", "both"],
  "aria-haspopup": ["false", "true", "menu", "listbox", "tree", "grid", "dialog"],
  "aria-orientation": ["horizontal", "vertical"],
  "aria-current": ["page", "step", "location", "date", "time", "true", "false"],
  "aria-sort": ["none", "ascending", "descending", "other"],
  dir: ["ltr", "rtl", "auto"], spellcheck: ["true", "false"],
  autocapitalize: ["none", "sentences", "words", "characters"],
  target: ["_blank", "_self", "_parent", "_top"],
  disabled: ["", "true", "false"], checked: ["", "true", "false"], selected: ["", "true", "false"],
  hidden: ["", "true", "false"], open: ["", "true", "false"], contenteditable: ["", "true", "false", "plaintext-only"],
  reversed: ["", "true", "false"],
};

/** Known values for `type` (HTML input types, plus `module` and the
 *  single/multiple group types the app uses), `role` (ARIA roles) and
 *  `autocomplete` / `rel` (HTML token lists), compared without regard to
 *  case. An ordinary word that happens to be a name is not in these lists,
 *  so it is left out. */
const KNOWN_VALUES: Record<string, ReadonlySet<string>> = {
  type: new Set(["hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range", "color", "checkbox", "radio", "file", "submit", "image", "reset", "button", "module", "single", "multiple"]),
  role: new Set(["alert", "alertdialog", "application", "article", "banner", "button", "cell", "checkbox", "columnheader", "combobox", "complementary", "contentinfo", "definition", "dialog", "directory", "document", "feed", "figure", "form", "generic", "grid", "gridcell", "group", "heading", "img", "link", "list", "listbox", "listitem", "log", "main", "marquee", "math", "menu", "menubar", "menuitem", "menuitemcheckbox", "menuitemradio", "navigation", "none", "note", "option", "paragraph", "presentation", "progressbar", "radio", "radiogroup", "region", "row", "rowgroup", "rowheader", "scrollbar", "search", "searchbox", "separator", "slider", "spinbutton", "status", "switch", "tab", "table", "tabpanel", "term", "textbox", "timer", "toolbar", "tooltip", "tree", "treegrid", "treeitem"]),
  autocomplete: new Set(["on", "off", "name", "honorific-prefix", "given-name", "additional-name", "family-name", "name-suffix", "nickname", "email", "username", "new-password", "current-password", "one-time-code", "organization-title", "organization", "street-address", "address-line1", "address-line2", "address-line3", "city", "state", "postal-code", "country", "country-name", "cc-name", "cc-given-name", "cc-additional-name", "cc-family-name", "cc-number", "cc-exp", "cc-exp-month", "cc-exp-year", "cc-csc", "cc-type", "transaction-amount", "transaction-currency", "language", "bday", "bday-day", "bday-month", "bday-year", "sex", "gender-identity", "url", "photo", "impp", "tel", "tel-country-code", "tel-national", "tel-area-code", "tel-local", "tel-extension", "webauthn"]),
  rel: new Set(["alternate", "author", "bookmark", "canonical", "dns-prefetch", "external", "help", "icon", "license", "manifest", "modulepreload", "next", "noopener", "noreferrer", "nofollow", "opener", "pingback", "preconnect", "prefetch", "preload", "prev", "search", "shortcut", "stylesheet", "tag", "user", "webmention"]),
};

/** Whether an allowlisted attribute's value is a fixed enum, a known
 *  standard value or a number, never text. `autocomplete` and `rel` hold
 *  several words: each one must be known. */
function allowedAttributeValue(name: string, value: string): boolean {
  const enums = ENUM_VALUES[name];
  if (enums) return enums.includes(value);
  const known = KNOWN_VALUES[name];
  if (known) {
    const tokens = value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!tokens.length) return false;
    return tokens.every((t) => known.has(t));
  }
  switch (name) {
    case "tabindex": case "start": case "aria-level": case "aria-valuenow": case "aria-valuemin": case "aria-valuemax":
      return /^-?\d+(\.\d+)?$/.test(value);
    default: return false;
  }
}

/** The mark on a clickable element (an `a`, `button`, `form`, `input`, `select`,
 *  `textarea` or `label`, or anything with `cursor: pointer`, and any element
 *  under one of those) whose text names a person: a name, email or login.
 *  Put it on the clickable element itself, never on the name inside it: a
 *  click anywhere in the element sends the element's whole text, so a mark
 *  on a child would miss clicks beside the name. posthog-js has no text-only
 *  mask for autocapture (`ph-no-capture` drops the whole click), so a click
 *  whose elements carry this mark keeps its attributes but sends no element
 *  text. Text inside a form, or under `cursor: pointer`, is sent the same
 *  way, so dialogs and dropdowns mark their form or trigger instead. */
const PERSON_TEXT = "attr__data-person-text";

/** Whether any element carries the person mark. */
function hasPersonText(elements: Record<string, any>[]): boolean {
  return elements.some((el) => PERSON_TEXT in el);
}

/** One element from posthog-js's `$elements`, reduced to what may be sent:
 *  its tag and position, its text only at `content`, and allowlisted
 *  attributes only. */
function sanitizeElement(el: Record<string, any>, content: boolean): Record<string, any> {
  const out: Record<string, any> = { tag_name: el.tag_name };
  if (content && typeof el.$el_text === "string") out.$el_text = el.$el_text;
  for (const k of Object.keys(el)) {
    if (!k.startsWith("attr__")) continue;
    const name = k.slice(6);
    const value = el[k];
    if (typeof value !== "string") continue;
    if (ALLOWED_ATTRIBUTES.has(name) && allowedAttributeValue(name, value)) out[k] = value;
  }
  if (typeof el.nth_child === "number") out.nth_child = el.nth_child;
  if (typeof el.nth_of_type === "number") out.nth_of_type = el.nth_of_type;
  return out;
}

/** The chain posthog-js builds from `$elements`, rebuilt from the reduced
 *  elements so nothing filtered out of `$elements` can reappear here. Same
 *  form as its `getElementsChainString`: attribute keys keep their `attr__`
 *  prefix, pairs are sorted by name, and values are escaped only by `\"`
 *  for a quote — backslashes are not doubled. */
function buildElementsChain(elements: Record<string, any>[], content: boolean): string {
  const escape = (s: string) => s.replace(/"|\\"/g, '\\"');
  return elements.map((el) => {
    const entries: [string, string][] = [];
    if (content && typeof el.$el_text === "string") entries.push(["text", el.$el_text.slice(0, 400)]);
    entries.push(["nth-child", String(el.nth_child ?? 0)], ["nth-of-type", String(el.nth_of_type ?? 0)]);
    for (const k of Object.keys(el)) if (k.startsWith("attr__")) entries.push([k, el[k]]);
    entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `${el.tag_name}:${entries.map(([k, v]) => `${escape(k)}="${escape(v)}"`).join("")}`;
  }).join(";");
}

/** Read a `$elements_chain` string as posthog-js builds it (its
 *  `getElementsChainString`): elements joined by `;`, each `tag[.class]*`
 *  then `:`, then `key="value"` pairs with no separator between them, values
 *  escaped only by `\"` for a quote. Semicolons, line breaks and `=` inside
 *  a value are literal. Returns `undefined` unless the whole string parses:
 *  a chain that does not parse completely is sent as `""`. A value ending in
 *  a backslash is ambiguous in this format (it reads as an escaped quote),
 *  so such a chain does not parse and is sent as `""`. */
function parseElementsChain(chain: string): Record<string, any>[] | undefined {
  const segments: string[] = [];
  let inQuote = false;
  let start = 0;
  for (let i = 0; i < chain.length; i++) {
    const c = chain[i];
    if (inQuote && c === "\\" && chain[i + 1] === '"') { i++; continue; }
    if (c === '"') inQuote = !inQuote;
    else if (c === ";" && !inQuote) { segments.push(chain.slice(start, i)); start = i + 1; }
  }
  if (inQuote) return undefined;
  segments.push(chain.slice(start));
  const elements: Record<string, any>[] = [];
  for (const segment of segments) {
    const colon = segment.indexOf(":");
    if (colon <= 0) return undefined;
    const parts = segment.slice(0, colon).split(".");
    if (!parts[0] || parts.slice(1).some((part) => !part)) return undefined;
    const el: Record<string, any> = { tag_name: parts[0] };
    const rest = segment.slice(colon + 1);
    if (!rest) return undefined;
    let i = 0;
    while (i < rest.length) {
      const eq = rest.indexOf('="', i);
      if (eq <= i) return undefined;
      const key = rest.slice(i, eq);
      let value = "";
      let j = eq + 2;
      let closed = false;
      while (j < rest.length) {
        if (rest[j] === "\\" && rest[j + 1] === '"') { value += '"'; j += 2; continue; }
        if (rest[j] === '"') { closed = true; j++; break; }
        value += rest[j]; j++;
      }
      if (!closed) return undefined;
      i = j;
      // A pair key is a plain name or an `attr__` attribute; anything else
      // (a class with a colon in the head, for example) is not a chain
      // posthog-js built, so the whole chain is rejected.
      if (!/^[A-Za-z0-9_-]+$/.test(key)) return undefined;
      if (key === "nth-child" || key === "nth-of-type") {
        if (!/^-?\d+$/.test(value)) return undefined;
        el[key === "nth-child" ? "nth_child" : "nth_of_type"] = Number(value);
      } else if (key === "text") el.$el_text = value;
      else if (key === "href") el.attr__href = value;
      else if (key === "attr_id") el.attr__id = value;
      else if (key.startsWith("attr__") && key.length > 6) el[key] = value;
      // Other names are dropped: they are not attributes posthog-js writes.
    }
    // posthog-js always writes both positions; without them this is not a
    // chain it built.
    if (typeof el.nth_child !== "number" || typeof el.nth_of_type !== "number") return undefined;
    elements.push(el);
  }
  return elements;
}

/** Selector-bearing fields in a web-vitals attribution object (a CSS selector
 *  can hold an element's id): the selector itself goes, the numbers stay.
 *  This cleaning and the survey cleaning in `sanitizeEvent` stay as a safety
 *  net: the current bundle cannot send web-vitals events or surveys, but if
 *  the bundle changes they would still be cleaned before they went out. */
function sanitizeWebVitals(properties: Record<string, any>): void {
  for (const k of Object.keys(properties)) {
    if (!k.startsWith("$web_vitals_") || !k.endsWith("_event")) continue;
    const metric = properties[k];
    if (!metric || typeof metric !== "object" || Array.isArray(metric)) continue;
    for (const field of Object.keys(metric)) {
      if (field === "target" || /Target$/.test(field)) delete metric[field];
    }
    const attribution = metric.attribution;
    if (attribution && typeof attribution === "object" && !Array.isArray(attribution)) {
      for (const field of Object.keys(attribution)) {
        if (/target|selector|entry/i.test(field)) delete attribution[field];
      }
      if (!Object.keys(attribution).length) delete metric.attribution;
    }
  }
}

/** Element data posthog-js builds for clicks and rage clicks:
 *  `$elements`, `$elements_chain`, `$element_selectors`, `$external_click_url`
 *  and attributes promoted from `data-ph-capture-attribute-*` onto the event.
 *  Heatmaps carry only coordinates, so they are covered by the address walk
 *  in `sanitizeEvent`. */
function sanitizeElementEvent(e: Record<string, any>, content: boolean): void {
  const p = e.properties;
  if (!p || typeof p !== "object") return;
  // Text may be sent only when the elements were read and none carries the
  // mark: with no element data, or a chain that does not parse, nobody knows
  // whether the element was marked, so $el_text goes too.
  let showText = false;
  if (Array.isArray(p.$elements)) {
    const raw = p.$elements.filter((el: any) => el && typeof el === "object") as Record<string, any>[];
    showText = content && !hasPersonText(raw);
    const reduced = raw.map((el) => sanitizeElement(el, showText));
    p.$elements = reduced;
    p.$elements_chain = buildElementsChain(reduced, showText);
  } else if (typeof p.$elements_chain === "string") {
    // The server config can ask posthog-js for the chain only, with no
    // `$elements`: the chain is then the only copy of the element data, so
    // read it, pass it through the same reduction and build it again.
    const parsed = parseElementsChain(p.$elements_chain);
    showText = content && !!parsed && !hasPersonText(parsed);
    p.$elements_chain = parsed ? buildElementsChain(parsed.map((el) => sanitizeElement(el, showText)), showText) : "";
  }
  if (!showText) delete p.$el_text;
  delete p.$element_selectors;
  delete p.$external_click_url;
  if ("$elements" in p || "$elements_chain" in p || "$event_type" in p) {
    // Anything posthog-js promoted from `data-ph-capture-attribute-*` lands
    // on the event as a plain property. Only `token` must stay (an event
    // without it is refused); `distinct_id` and the app's own registered
    // properties stay too, and every other plain property goes.
    for (const k of Object.keys(p)) {
      if (!k.startsWith("$") && !["token", "distinct_id", "surface", "telemetry_level"].includes(k)) delete p[k];
    }
  }
  sanitizeWebVitals(p);
}

/** Whether this build can send at all: release builds carry a key, builds from source don't. */
export const HAS_KEY = !!KEY;

let posthog: PostHog | null = null;
let started = false;
let level: TelemetryLevel = "off";
let surface = "app";
// Applied in order: loading the library is async, and a later status must not overtake an earlier one.
let chain: Promise<void> = Promise.resolve();

/** A hash like `#/p/prj_123/work` as its route pattern (`#/p/:project/work`): no ids, no names. */
export function routePattern(hash: string): string {
  const r = parseRoute(hash);
  return "#/" + ROUTES[r.name];
}

const SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i;
const URL_TOKEN = /[a-z][a-z0-9+.-]*:\/\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))+|\/v1\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))*|#\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))+/gi;

/** Hosts whose name (and port) may be sent: the person's own machine and the app's own. */
const LOCAL_HOSTS = new Set(["localhost", "127.0.0.1", "::1", "tauri.localhost"]);

/** Whether a bare host (with or without a port) is one of the person's own. */
function isLocalHost(host: string): boolean {
  const bare = host.startsWith("[") ? (host.slice(1).split("]")[0] ?? "") : host.split(":")[0] ?? "";
  return LOCAL_HOSTS.has(bare.toLowerCase());
}

/** A key that is itself an address (a heatmap key, for example) is cleaned; any other key is left. */
const isAddressKey = (k: string) => SCHEME.test(k) || k.startsWith("#/") || k.startsWith("/v1/");

/** One address token (any scheme's URL, an API path or a hash route) as its pattern:
 *  no ids, no query. A built file (`/assets/<file>.js` or `.css`) keeps its file, line and
 *  column, so exception reports still point at the code. */
function addressPattern(token: string): string {
  if (SCHEME.test(token)) {
    const asset = /^([a-z][a-z0-9+.-]*:\/\/[^\s"'<>\])}]*?\/assets\/[^/]*\.(?:js|css))(?::(\d+))(?::(\d+))?$/i.exec(token);
    if (asset) return urlPattern(asset[1]) + (asset[2] ? `:${asset[2]}${asset[3] ? `:${asset[3]}` : ""}` : "");
    return urlPattern(token);
  }
  if (token.startsWith("#/")) return routePattern(token);
  return apiPattern(token);
}

/** A token as its pattern, keeping a closing bracket or punctuation at the very end
 *  (a stack line's `)`, a sentence's `.`) back in the text around it. */
function patternWithSuffix(token: string): string {
  let core = token;
  let suffix = "";
  while (core.length > 1 && ")]}>'.,;:!?".includes(core[core.length - 1])) { suffix = core[core.length - 1] + suffix; core = core.slice(0, -1); }
  return addressPattern(core) + suffix;
}

/** Clean one string: whole addresses become patterns, and addresses inside longer text (an
 *  exception's message or stack, a link address in click data) are cleaned in place. */
function cleanString(s: string): string {
  const trimmed = s.trim();
  // Two addresses joined by a comma are text, not one address: the comma ends the first.
  const joined = /,[a-z][a-z0-9+.-]*:\/\//i.test(trimmed);
  if (!joined && !/\s/.test(trimmed) && (SCHEME.test(trimmed) || trimmed.startsWith("#/") || trimmed.startsWith("/"))) return patternWithSuffix(trimmed);
  return s.replace(URL_TOKEN, (m) => patternWithSuffix(m));
}

/** A bare host field (`$host`, `$referring_domain`, and their `$initial_` and
 *  `$session_entry_` forms): a host cannot be told from a word, so these are the one
 *  place a check on property names is right. */
function isHostProperty(k: string): boolean {
  let base = k;
  for (const prefix of ["$initial_", "$session_entry_"]) if (base.startsWith(prefix)) base = base.slice(prefix.length);
  return base === "$host" || base === "host" || base === "$referring_domain" || base === "referring_domain";
}

/** A bare host: kept (with its port) only for the person's own, otherwise one fixed word. */
function cleanHost(v: string): string {
  if (v === "$direct") return v;
  let host = v;
  if (SCHEME.test(v)) { try { host = new URL(v).host; } catch { return "self-hosted"; } }
  else host = v.split(/[/?#]/)[0] ?? "";
  if (!host) return "self-hosted";
  return isLocalHost(host) ? host : "self-hosted";
}

/** The one walk, for events and for stored values alike: every address string and every
 *  address key, at any depth, becomes its pattern. Keys that collapse to the same pattern
 *  (two heatmap keys) keep each other's data, joined. */
function cleanWalk(v: any, dropTitle: boolean): any {
  if (typeof v === "string") return cleanString(v);
  if (Array.isArray(v)) { for (let i = 0; i < v.length; i++) v[i] = cleanWalk(v[i], dropTitle); return v; }
  if (v && typeof v === "object") {
    for (const k of Object.keys(v)) {
      if (k === "$title" && dropTitle) { delete v[k]; continue; }
      const nk = isAddressKey(k) ? addressPattern(k) : k;
      const nv = isHostProperty(k) && typeof v[k] === "string" ? cleanHost(v[k]) : cleanWalk(v[k], dropTitle);
      if (nk === k) { v[k] = nv; continue; }
      if (nk in v) {
        const ex = v[nk];
        v[nk] = Array.isArray(ex) && Array.isArray(nv) ? [...ex, ...nv] : Array.isArray(ex) ? [...ex, nv] : Array.isArray(nv) ? [ex, ...nv] : [ex, nv];
      } else v[nk] = nv;
      delete v[k];
    }
  }
  return v;
}

/** At `usage`, an automatic error event keeps its type and stack but not its message:
 *  messages name file paths and ids. `$exception_list[].value`, `$exception_message`,
 *  `$exception_values` and the text in `$exception_steps` go; at `content` they stay. */
function scrubExceptionText(v: any, inException: boolean): any {
  if (Array.isArray(v)) return v.map((x) => scrubExceptionText(x, inException));
  if (!v || typeof v !== "object") return v;
  for (const k of Object.keys(v)) {
    if (k === "$exception_message" || k === "$exception_values" || k === "$sentry_exception_message") { delete v[k]; continue; }
    if (k === "$exception_steps") { stripText(v[k]); continue; }
    const child = inException || k === "$exception_list" || k === "$sentry_exception";
    if (child && k === "value") { delete v[k]; continue; }
    scrubExceptionText(v[k], child);
  }
  return v;
}

/** Remove every string value in a value (exception steps are breadcrumbs: keep their
 *  shape, timestamps and counts, not their text). */
function stripText(v: any): void {
  if (Array.isArray(v)) { for (let i = v.length - 1; i >= 0; i--) { if (typeof v[i] === "string") v.splice(i, 1); else stripText(v[i]); } return; }
  if (!v || typeof v !== "object") return;
  for (const k of Object.keys(v)) { if (typeof v[k] === "string") delete v[k]; else stripText(v[k]); }
}

/** Every address in an event, at any depth, becomes its pattern: properties, $set/$set_once
 *  and heatmap data alike. This runs in `before_send` over the whole event, so a new
 *  address-bearing field is covered by default. (The flags request's initial person
 *  properties never reach before_send; those are replaced at init, below.) */
export function sanitizeEvent<T extends object>(e: T & Record<string, any>, l: TelemetryLevel = level, surf: string = surface): T {
  if (!e) return e;
  const cleaned = cleanWalk(e, l !== "content");
  // The console is full of other people's names, emails and logins, so it
  // sends no element text at either level. The decision rests on the
  // surface analytics was started with, never on the page address.
  sanitizeElementEvent(cleaned, l === "content" && surf !== "console");
  return (l !== "content" ? scrubExceptionText(cleaned, false) : cleaned) as T;
}

/** posthog-js config for a level. Element attributes are allowlisted in
 *  `sanitizeEvent` (the gate every event passes); the ignorelist here keeps
 *  the worst of them out of the elements posthog-js builds in the first
 *  place, at both levels. Dead clicks and web vitals are switched off
 *  explicitly: left unset, posthog-js would follow the project's server
 *  setting, so a bundle that has the code would send them anyway. A boolean
 *  here wins over the server setting in both places (its dead-click check
 *  returns a boolean config value directly, and its web-vitals `isEnabled`
 *  returns a boolean `capture_performance` directly). */
export function analyticsConfig(l: TelemetryLevel, surf: string = surface) {
  return {
    mask_all_text: l !== "content" || surf === "console",
    mask_all_element_attributes: false,
    autocapture: { element_attribute_ignorelist: ELEMENT_ATTRIBUTE_IGNORELIST },
    capture_dead_clicks: false,
    capture_performance: false,
  };
}

/** Starts, changes or stops analytics to match quarkd's telemetry status. The library is only
 * loaded once a level above off is in effect. */
export function applyTelemetry(status: TelemetryStatus | null, who?: Who) {
  chain = chain.then(() => apply(status, who)).catch((e) => console.warn("analytics", e));
}

/** A Quark Cloud person, for the console: events are theirs, grouped under the org (ids only). */
export interface Who { surface: string; user: string; org: string }

/** A page address with its ids hidden: the path as an API pattern, the hash as a route pattern.
 *  The host (with its port) is kept only for the person's own machine and the app's own;
 *  every other host becomes `self-hosted`. An address that does not parse is not sent at all. */
export function urlPattern(u: string): string {
  let url: URL;
  try { url = new URL(u); } catch { return "self-hosted"; }
  const path = /^\/assets\/[^/]*\.(?:js|css)$/i.test(url.pathname) ? url.pathname : apiPattern(url.pathname);
  return `${url.protocol}//${isLocalHost(url.host) ? url.host : "self-hosted"}` + path + (url.hash ? routePattern(url.hash) : "");
}

/** Whether telemetry can be sent at all: this build carries a key, or the Quark Cloud it runs on
 * was deployed with one. Without either it is off and not shown anywhere. */
export function canSend(status: TelemetryStatus | null): boolean {
  return !!(KEY || status?.key);
}

/** Clean every address in posthog-js's stored values (first address, session props…),
 *  at any depth, before it starts and again after its first capture. The same walk as
 *  events: any address string or address key becomes its pattern, no field names. */
function cleanStoredAddresses() {
  try {
    for (const store of [localStorage, sessionStorage]) {
      for (let i = 0; i < store.length; i++) {
        const key = store.key(i);
        if (!key?.startsWith("ph_")) continue;
        const raw = store.getItem(key);
        if (!raw) continue;
        try {
          const after = JSON.stringify(cleanWalk(JSON.parse(raw), false));
          if (after !== raw) store.setItem(key, after);
        } catch { /* not JSON: leave it */ }
      }
    }
  } catch { /* storage unavailable: init still replaces the first address below */ }
}

async function apply(status: TelemetryStatus | null, who?: Who) {
  surface = who?.surface ?? "app";
  const key = KEY || status?.key || undefined;
  const next: TelemetryLevel = key && status ? status.effective : "off";
  if (next !== "off" && who && posthog && started) {
    posthog.identify(who.user);
    posthog.group("org", who.org);
  }
  if (next === level) return;
  level = next;
  if (next === "off") {
    if (started && posthog) posthog.opt_out_capturing();
    return;
  }
  // An older version may have stored an address uncleaned. Clean it before the
  // library starts, so even its first flags request cannot carry it.
  cleanStoredAddresses();
  if (!posthog) posthog = (await import("posthog-js/no-external")).default as unknown as PostHog;
  if (!started) {
    started = true;
    posthog.init(key!, {
      api_host: status!.host,
      ...analyticsConfig(next),
      // One id for the install, shared with quarkd's events (no person profile for it), or the
      // Quark Cloud person in the console.
      bootstrap: { distinctID: who?.user ?? status!.install_id },
      person_profiles: "identified_only",
      persistence: "localStorage",
      capture_pageview: false,
      capture_pageleave: false,
      capture_exceptions: true,
      enable_heatmaps: true,
      disable_surveys: true,
      disable_conversations: true,
      disable_session_recording: true,
      mask_personal_data_properties: true,
      before_send: (e) => sanitizeEvent(e),
    });
    // The flags request is built from the initial person properties posthog-js stores at
    // init, and it never passes through before_send. Replace that stored address with its
    // pattern at once, so the flags request carries no ids or query values either.
    posthog.register({ $initial_person_info: { r: document.referrer ? urlPattern(document.referrer) : "$direct", u: urlPattern(location.href) } });
    posthog.register({ surface: who?.surface ?? "app", telemetry_level: next });
    if (who) { posthog.group("org", who.org); posthog.capture("$pageview"); } else screen(location.hash);
    // The first capture writes session properties from the current address; clean those too.
    // (Its save is debounced, so clean again once it has landed.)
    cleanStoredAddresses();
    setTimeout(cleanStoredAddresses, 1000);
    return;
  }
  posthog.opt_in_capturing();
  posthog.set_config(analyticsConfig(next));
  posthog.register({ telemetry_level: next });
}

/** Records the screen the person opened, by route pattern. */
export function screen(hash: string) {
  if (!started || !posthog || level === "off") return;
  posthog.capture("$pageview", { screen: parseRoute(hash).name });
}

/** A named product event from the app. Properties are counts and enums only, never text. */
export function track(event: string, properties?: Record<string, string | number | boolean>) {
  if (!started || !posthog || level === "off") return;
  posthog.capture(event, properties);
}

/**
 * An API path as a pattern: any segment that isn't a short lowercase word (an id, a name, a
 * number, an encoded value) becomes `:id`, and the query is dropped.
 * `/v1/projects/prj_1/tasks/tsk_2/messages?x=1` → `/v1/projects/:id/tasks/:id/messages`.
 */
export function apiPattern(path: string): string {
  const bare = path.split(/[?#]/)[0];
  const parts = bare.split("/");
  return parts
    .map((s, i) => {
      // A repository, memory or archived memory is always a name, even a short lowercase word.
      const named = i > 0 && (parts[i - 1] === "repos" || parts[i - 1] === "memories"
        || (parts[i - 2] === "memory" && parts[i - 1] === "archive"));
      return i === 0 || s === "" || (!named && /^(v\d+|[a-z][a-z.-]{0,23})$/.test(s)) ? s : ":id";
    })
    .join("/");
}

/**
 * One change the person made through the daemon's API (any call but a read), as `app_action`
 * with the method, route pattern and whether it worked. Shows which features are used, with no
 * ids, names or bodies.
 */
export function apiAction(method: string, path: string, ok: boolean) {
  if (!started || !posthog || level === "off") return;
  const m = method.toUpperCase();
  if (m === "GET" || m === "HEAD" || m === "OPTIONS") return;
  posthog.capture("app_action", { method: m, route: apiPattern(path), ok });
}

observeActions(apiAction);
