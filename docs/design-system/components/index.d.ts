import type { ReactNode, ButtonHTMLAttributes, InputHTMLAttributes, TextareaHTMLAttributes, SelectHTMLAttributes } from 'react';

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  /** primary: the one action this view is for. danger: Revoke, Demote, Reject. */
  variant?: 'primary' | 'secondary' | 'ghost' | 'danger';
  /** lg only for the primary button at the foot of a decision page. */
  size?: 'md' | 'lg';
  children: ReactNode;
}

export interface FilterChipProps { label: string; count?: number; selected?: boolean; onClick?: () => void; }

export interface StatusDotProps {
  status: 'ok' | 'busy' | 'warn' | 'danger' | 'idle' | 'agent';
  /** Give a label only when no words beside the dot say the same thing. */
  label?: string;
}

export interface BadgeProps { tone?: 'agent' | 'action' | 'neutral'; children: ReactNode; }

export interface ProductMarkProps {
  /** Which brand mark: the cell with its product figure. quark-systems is the parent brand. */
  product: 'quark' | 'gluon' | 'quark-systems';
  /** The words beside the mark when they are not the product's own name: "Quark Cloud" in the console. */
  name?: string;
  /** Default true. false keeps the name for screen readers only. */
  showName?: boolean;
  /** Default false: the bare mark in the product color. true: the mark in on-fill on a 22px product-colored tile, for a list of products. */
  tile?: boolean;
  /** The bare mark's size, default 20. Keep it under 24; larger marks are the Logos SVGs. */
  size?: number;
}

export interface OptionCardProps {
  name: string; value?: string; checked?: boolean;
  title: string; description?: string;
  /** Marks the option an agent or classifier recommends. */
  recommended?: boolean;
  /** One line, shown as "Why: ..." in agent purple. */
  why?: string;
}

export interface FieldListProps { fields: { label: string; value: ReactNode }[]; }

export interface AgentCalloutProps {
  /** Uppercase label. Default "Needs your call". */
  label?: string;
  /** Mono meta line: record id and age. */
  meta?: string;
  title: string;
  children?: ReactNode;
  actions?: ReactNode[];
}

export interface EvidenceItem {
  status?: StatusDotProps['status'];
  text: string;
  /** Where the event came from: source, subject, rule id or pack version. Shown in mono. */
  source?: string;
  value?: string;
}
export interface EvidenceListProps { items: EvidenceItem[]; label?: string; }

export interface TierChipProps { tier: 0 | 1 | 2; compact?: boolean; }

export interface RingChipProps { ring: 'adopt' | 'trial' | 'assess' | 'hold'; name?: string; }

export interface RuleStateProps { state: 'guidance' | 'observation' | 'enforcement'; }

export interface AiLabelProps { involvement: 'ai-drafted' | 'ai-assisted' | 'human-authored'; }

export interface CountdownProps {
  /** Window length. Default 72. */
  totalHours?: number;
  hoursLeft: number;
  /** What happens when time runs out. */
  note?: string;
}

export interface AccuracyMeterProps {
  /** 0 to 1. */
  falsePositiveRate: number;
  /** The promotion bar, 0 to 1. Default 0.05. */
  threshold?: number;
  period?: string;
  fired?: number; confirmed?: number; suppressed?: number; passed?: number;
}

export interface FieldProps {
  /** Visible label. Every Gluon field has one; never rely on the placeholder. */
  label?: string;
  /** Keeps the label for screen readers only. For toolbar search and filter boxes with no room for one. */
  hideLabel?: boolean;
  /** Helper text under the control, tied to it with aria-describedby. */
  helper?: string;
  /** Error message. Shown with an icon under the control, replaces helper, sets aria-invalid. */
  error?: string;
  /** Marks the field invalid without a message (use when the message sits elsewhere). */
  invalid?: boolean;
  /** Adds the required marker and aria-required. */
  required?: boolean;
  /** Cap for the character count. The field does not truncate; over the cap the count and the field turn invalid. */
  maxLength?: number;
  /** Shows "n / max" (or "n") in mono under the control. */
  showCount?: boolean;
  value?: string;
  defaultValue?: string;
  id?: string;
  className?: string;
}

export interface TextInputProps extends FieldProps, Omit<InputHTMLAttributes<HTMLInputElement>, 'size' | 'value' | 'defaultValue' | 'maxLength'> {
  /** sm (30px) in toolbars beside filter chips; md (34px) in forms. */
  size?: 'sm' | 'md';
  /** Leading icon. search for search boxes, filter for filter fields. */
  icon?: 'search' | 'filter';
  /** Shows a clear button while the field has a value. */
  clearable?: boolean;
  onClear?: () => void;
}

export interface TextareaProps extends FieldProps, Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, 'value' | 'defaultValue' | 'maxLength' | 'rows'> {
  /** Starting height in lines. Default 3. */
  rows?: number;
  /** Grows with content up to this many px, then scrolls. Default 240. */
  maxHeight?: number;
}

export type SortDir = 'asc' | 'desc';
export interface SortState { key: string; dir: SortDir; }

export interface TableColumn<Row = any> {
  /** Field read from the row (and the sort key reported to onSortChange). */
  key: string;
  header: string;
  /** text (default), number (right-aligned, tabular), date, status ({status,label} → StatusDot; {badge:true,tone,label} → Badge), chip (give render: RingChip, TierChip, RuleState), action (right-aligned Buttons; clicks do not open the row). */
  type?: 'text' | 'number' | 'date' | 'status' | 'chip' | 'action';
  /** Own renderer; required for chip and action. */
  render?: (row: Row) => ReactNode;
  /** Fixed width in px (or any CSS width). Omit for a flexible column that shares the remaining width. */
  width?: number | string;
  /** One line with an ellipsis; the full text is the cell's title (tooltip). */
  truncate?: boolean;
  /** Let long text wrap instead. */
  wrap?: boolean;
  /** Mono type for ids, sequence numbers and rule names. */
  mono?: boolean;
  /** ink at 500 weight: the column that names the row. */
  primary?: boolean;
  sortable?: boolean;
  /** Screen-reader name for the sort button when the header is abbreviated. */
  ariaLabel?: string;
  headerTitle?: string;
}

export interface TableProps<Row = any> {
  columns: TableColumn<Row>[];
  /** Rows for this page, already sorted and filtered. The table never sorts data itself. */
  rows: Row[];
  /** Default row.id. */
  rowKey?: (row: Row) => string | number;
  /** Spoken name for a row's checkbox and disclosure. Default: the key. */
  rowLabel?: (row: Row) => string;
  /** Caption for screen readers, and the scroll region's name. */
  label?: string;
  density?: 'comfortable' | 'dense';
  /** Current sort; null when unsorted. */
  sort?: SortState | null;
  /** Called with the next sort (asc → desc, and back to asc; null only with sortClears). */
  onSortChange?: (sort: SortState | null) => void;
  sortClears?: boolean;
  /** Opens a detail area under the row. Its presence adds the disclosure column. */
  renderDetail?: (row: Row) => ReactNode;
  expandedKeys?: (string | number)[];
  defaultExpandedKeys?: (string | number)[];
  onExpandedChange?: (keys: (string | number)[]) => void;
  /** Only one row open at a time. */
  singleExpand?: boolean;
  /** Rows the whole row opens on click or Enter instead of toggling detail. With rowHref, plain clicks come here (so a router can handle them) while modified and middle clicks open the href in a new tab. */
  onRowClick?: (row: Row, event?: Event) => void;
  /** Makes each row a link. The primary cell holds a real anchor (middle-click, "open in new tab", copy link); a click anywhere else on the row follows it, and ⌘/Ctrl/Shift-click or middle-click open a new tab. */
  rowHref?: (row: Row) => string;
  /** Adds the checkbox column, a select-all box and the "n selected" bar. */
  selectable?: boolean;
  selectedKeys?: (string | number)[];
  onSelectionChange?: (keys: (string | number)[]) => void;
  /** Buttons shown in the selection bar. */
  selectionActions?: ReactNode;
  isRowDisabled?: (row: Row) => boolean;
  /** Pins the first data column while scrolling sideways. */
  stickyFirstColumn?: boolean;
  /** Scroll inside the table at this height; the header stays in view. Required for virtualize. */
  maxHeight?: number;
  /** Windowed rendering for large sets. Rows must be one height (45 comfortable, 35 dense) and expanded detail a fixed detailHeight. */
  virtualize?: { rowHeight?: number; overscan?: number; detailHeight?: number } | boolean;
  /** Width each flexible column is guaranteed before the box scrolls sideways. Default 160. */
  flexMinWidth?: number;
  /** Total rows when more exist than are rendered (aria-rowcount). */
  rowCount?: number;
  state?: 'ready' | 'loading' | 'empty' | 'no-matches' | 'error';
  skeletonRows?: number;
  emptyTitle?: string;
  emptyMessage?: string;
  emptyAction?: ReactNode;
  errorTitle?: string;
  errorMessage?: string;
  onRetry?: () => void;
  retryLabel?: string;
  id?: string;
  className?: string;
}

export interface PaginationProps {
  /** pages: prev/next with page numbers and a size selector. cursor: earlier/later only. load-more: one button that appends. */
  mode?: 'pages' | 'cursor' | 'load-more';
  /** Labels the nav landmark. Default "Pagination" / "More rows". */
  label?: string;
  page?: number;
  pageSize?: number;
  /** Default [25, 50, 100]. */
  pageSizes?: number[];
  /** Omit when unknown: the label then reads "Showing 26–50" with no total and Next stays enabled until hasNext is false. */
  total?: number;
  /** Reads "of about N". */
  approximate?: boolean;
  /** Override the derived prev/next availability (cursor mode needs these). */
  hasPrev?: boolean;
  hasNext?: boolean;
  loading?: boolean;
  onPageChange?: (page: number) => void;
  onPageSizeChange?: (size: number) => void;
  sizeLabel?: string;
  /** cursor mode */
  onPrev?: () => void;
  onNext?: () => void;
  prevLabel?: string;
  nextLabel?: string;
  /** cursor mode: what the status reads, e.g. "seq 48,120 – 48,169". Takes precedence over loaded. */
  statusText?: string;
  pageCount?: number;
  /** Noun for counts: "events", "records". Default "rows". */
  itemNoun?: string;
  /** cursor mode: rows arrived at the top since the person last looked. Shows a "Show n new events" pill; onShowNew jumps to the latest. */
  newCount?: number;
  onShowNew?: () => void;
  newLabel?: (n: number) => string;
  /** load-more and cursor modes: rows loaded so far. In cursor mode with no total this reads "N events loaded"; with total (or approximate) "N of about M events". */
  loaded?: number;
  onLoadMore?: () => void;
  /** load-more button text; default "Show the next N". A function receives N. */
  loadMoreLabel?: string | ((n: number) => string);
}

export interface SelectOption { value: string; label: string; disabled?: boolean; }
export interface SelectProps extends FieldProps, Omit<SelectHTMLAttributes<HTMLSelectElement>, 'size' | 'value' | 'defaultValue'> {
  options: (SelectOption | string)[];
  /** First, empty option. Disabled (unchoosable) when the field is required. */
  placeholder?: string;
  /** sm (30px) in toolbars; md (34px) in forms. */
  size?: 'sm' | 'md';
}

export interface CodeBlockProps {
  /** A string, or any value to show as pretty-printed JSON. */
  code: string | object;
  /** Shown in the head row in mono, e.g. "payload · json". */
  title?: string;
  language?: string;
  /** Default true. */
  copy?: boolean;
  lineNumbers?: boolean;
  /** 1-based lines to tint with action-tint (needs lineNumbers). */
  highlightLines?: number[];
  /** Wrap long lines instead of scrolling sideways. */
  wrap?: boolean;
  /** Scroll inside the block past this many px. */
  maxHeight?: number;
  label?: string;
  className?: string;
}

export interface DrawerProps {
  /** Default true; false renders nothing. */
  open?: boolean;
  /** inline: a right rail inside the page layout (role complementary). overlay: floats over the page with a scrim, modal, Escape and scrim click close it. */
  mode?: 'inline' | 'overlay';
  title: string;
  /** Mono line above the title: an id, a sequence number, a rule name. */
  eyebrow?: string;
  children?: ReactNode;
  /** Buttons at the foot. */
  footer?: ReactNode;
  onClose?: () => void;
  closeLabel?: string;
  /** Record navigation arrows in the head. */
  onPrev?: () => void;
  onNext?: () => void;
  prevLabel?: string;
  nextLabel?: string;
  /** Override the drawer-width token for this one. */
  width?: number;
  /** Focus the title on open (default true) and return focus on close (default true). */
  autoFocus?: boolean;
  returnFocus?: boolean;
  id?: string;
  className?: string;
}

/** One of the 16px stroke glyphs. Same set as the app's ui/Icon.tsx. */
export type IconName = 'doc' | 'page' | 'diagram' | 'image' | 'data' | 'file' | 'pin' | 'download' | 'expand' | 'collapse' | 'compare'
  | 'comment' | 'inbox' | 'side-chat' | 'restore' | 'reveal' | 'link' | 'archive' | 'edit' | 'close' | 'grid' | 'list' | 'plus' | 'search' | 'library'
  | 'decision' | 'worker' | 'pull-request' | 'id-card' | 'repository' | 'compass' | 'fork' | 'shield-check' | 'bell'
  | 'arrow-up' | 'chevron-right' | 'chevron-down' | 'check' | 'arrow-down' | 'cloud' | 'server' | 'pulse'
  | 'home' | 'people' | 'usage' | 'settings' | 'open' | 'lock' | 'more' | 'computer' | 'window';

export interface IconProps {
  name: IconName;
  /** Pixels, default 16. */
  size?: number;
  /** Names the icon for screen readers; without it the icon is decorative (aria-hidden). */
  label?: string;
  className?: string;
}

export interface IconButtonProps {
  /** Required: becomes aria-label and the tooltip. */
  label: string;
  icon?: IconName;
  /** Default ghost (the app's quiet). */
  variant?: 'secondary' | 'ghost' | 'danger';
  disabled?: boolean;
  onClick?: () => void;
  /** A custom glyph in place of `icon`. */
  children?: ReactNode;
  className?: string;
}

export interface Segment { value: string; label: string; icon?: IconName; /** Show only the icon; label stays as its name. */ iconOnly?: boolean }
export interface SegmentedControlProps {
  /** Names the group, e.g. "View". */
  label: string;
  segments: Segment[];
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  className?: string;
}

export interface Tab { value: string; label: string; icon?: IconName; count?: number; /** Shows a close button; Delete closes it from the keyboard. */ closable?: boolean }
export interface TabsProps {
  label: string;
  tabs: Tab[];
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  onClose?: (value: string) => void;
  /** pill: the project panel's tabs (Issues, Library, open artifacts, workers). underline: views inside one panel. Default pill. */
  variant?: 'pill' | 'underline';
  className?: string;
}

export type LibraryKind = 'doc' | 'page' | 'diagram' | 'image' | 'data' | 'file';

export interface KindMarkProps { kind: LibraryKind; /** Square size in px, default 28; the glyph is 57% of it. */ size?: number }

export interface ArtifactCardProps {
  kind: LibraryKind;
  title: ReactNode;
  summary?: ReactNode;
  /** Who made it, in words: "Coordinator", a worker's task, "You". */
  maker: string;
  /** The project's name, when the list spans projects. */
  project?: string;
  version: number;
  /** When it last changed, in words ("4m ago"). */
  updated: string;
  pinned?: boolean;
  archived?: boolean;
  href?: string;
  onOpen?: () => void;
  className?: string;
}

export interface ObjectRefProps {
  kind: 'decision' | 'worker' | 'pull-request' | 'artifact' | 'issue' | 'side-chat';
  /** Short handle: D-14, #95, or for an artifact "Document · v3". */
  tag?: string;
  title: ReactNode;
  status?: { label: string; tone: 'ok' | 'busy' | 'warn' | 'danger' | 'idle' | 'agent' };
  /** One line under the title: an artifact's change note. */
  summary?: ReactNode;
  href?: string;
  /** Buttons under the card, e.g. Open and Compare for an artifact. */
  actions?: ReactNode;
  className?: string;
}

export interface ProseProps { children?: ReactNode; className?: string }

/** The margin beside an artifact: Open and Resolved counts, the thread cards, resolved ones folded. */
export interface CommentThreadProps {
  open?: number;
  resolved?: number;
  /** "Resolve all done", when more than one thread is Done. */
  headActions?: ReactNode;
  /** ThreadCards, level with their spots. */
  children?: ReactNode;
  /** The resolved threads, folded: "2 resolved threads folded · Show", then folded ThreadCards. */
  folded?: ReactNode;
  emptyText?: string;
  label?: string;
  className?: string;
}
/** One comment thread: a side chat anchored to quoted words or a pinned element. */
export interface ThreadCardProps {
  n?: number;
  /** Words, Element or Whole artifact. */
  kind?: 'Words' | 'Element' | 'Whole artifact';
  /** new (the comment being written), working, queued, done (Done · vN, or Answered without a change), needs_you, failed, resolved (folded to one line). */
  state?: 'new' | 'working' | 'queued' | 'done' | 'needs_you' | 'failed' | 'resolved';
  /** The version its change made. */
  version?: number;
  quote?: string;
  /** You and Quark; Quark's are CitedAnswers. */
  messages?: { who: 'You' | 'Quark' | string; text: ReactNode; sources?: { title: string; meta?: string; href?: string }[] }[];
  /** A trail step, e.g. "Changed in v3". */
  status?: string;
  /** While working: what it is doing; `stop` is its Stop button. */
  working?: ReactNode;
  stop?: ReactNode;
  /** The new comment's Textarea, or a reply's. */
  field?: ReactNode;
  /** Comment; or Resolve, Undo, Reply; or Reopen. Never a recipient to choose. */
  actions?: ReactNode;
  /** resolved: the one line it folds to. */
  title?: ReactNode;
  selected?: boolean;
  className?: string;
}
export interface CommentPinProps { n: number; done?: boolean; className?: string }

export type ActivityDot = 'running' | 'needs-you' | 'ok' | 'failed' | 'person' | 'info';
/** One row's part of the rail (from `railFor`). Lane 0 is the main lane. */
export interface ActivityRailRow {
  lane: number;
  segs: { lane: number; from: 'top' | 'dot'; to: 'bottom' | 'dot' }[];
  /** A worker lane forking off the main lane at this row, or merging back. */
  link?: { lane: number; kind: 'fork' | 'merge' } | null;
}
export interface ActivityItem {
  key: string;
  /** RFC 3339; shown as a local time. */
  at: string;
  dot: ActivityDot;
  /** Who: a mark and a name. */
  who: ReactNode;
  /** A short word for the kind of moment: edit, decision, PR. */
  kind?: string;
  /** A word beside the kind; never carried by colour alone. */
  badge?: { label: string; tone: 'failed' | 'busy' | 'needs-you' | 'ready' };
  text: ReactNode;
  /** Longer text, folded behind More. */
  detail?: ReactNode;
  /** ActivityChips: files, workers, PRs, issues. */
  chips?: ReactNode;
  /** A card answered in place: an inline decision or a memory to keep. */
  card?: ReactNode;
  /** A group label above this moment, such as a day. */
  group?: string;
  rail?: ActivityRailRow;
}
export interface ActivityLogProps {
  /** Oldest first. */
  items: ActivityItem[];
  /** Lanes the rail uses (`railFor(...).lanes`). */
  lanes?: number;
  empty?: ReactNode;
  /** Above the oldest moment, e.g. a Show earlier button. */
  before?: ReactNode;
  label?: string;
  /** Scroll to new moments unless the reader scrolled up. Default true. */
  follow?: boolean;
  /** Max height in px for a standalone log. */
  height?: number;
  className?: string;
}
export interface ActivityChipProps { href?: string; title?: string; children?: ReactNode; className?: string }
/** Lays out the rail for rows oldest first: `worker` marks a worker's own row, `starts` the main-lane row that started one, `ends` its last row. Up to 3 worker lanes; more share the last. */
export declare function railFor(rows: { worker?: string | null; starts?: string | null; ends?: boolean }[]): { rows: ActivityRailRow[]; lanes: number };

/** A suggestion under a SearchBox. */
export interface SearchSuggestion { id: string; /** What it is, e.g. "Section" or "Setting". */ kind?: string; label: ReactNode; /** A second line, e.g. where it lives. */ detail?: ReactNode }

export interface SearchBoxProps {
  value: string;
  onChange: (value: string) => void;
  /** Names the box for screen readers; the placeholder is only an example. */
  label: string;
  placeholder?: string;
  /** Shown while the box has focus; the caller filters them by value. */
  suggestions?: SearchSuggestion[];
  /** The heading over the suggestions, e.g. "Jump to". */
  suggestionsLabel?: string;
  onPick?: (id: string) => void;
  className?: string;
}

export interface SectionNavItem { id: string; label: string; icon: IconName; href?: string; count?: number; /** An action dot, e.g. a setting here differs from its default. */ marked?: boolean; markLabel?: string }

export interface SectionNavProps {
  /** Names the nav. */
  label: string;
  items: SectionNavItem[];
  /** The selected id, or null while a search shows every section. */
  current: string | null;
  onPick?: (id: string) => void;
  className?: string;
}

export interface SettingGroupProps { id?: string; title: ReactNode; /** The question the group answers. */ question?: ReactNode; icon?: IconName; children: ReactNode; className?: string }

export interface SettingRowProps {
  /** The anchor a link to this setting scrolls to. */
  id?: string;
  /** Says what it does. */
  title: string;
  help?: ReactNode;
  /** The search text, marked in the title. */
  query?: string;
  /** Right-aligned beside the title: a Toggle, a Select, a short input. */
  control?: ReactNode;
  /** Small status bits under the help line: Badges, a problem. */
  tags?: ReactNode;
  /** Outlined, e.g. after a jump from search. */
  focused?: boolean;
  /** Wider content under the title: a list, a picker, a form. */
  children?: ReactNode;
  className?: string;
}

export interface HighlightProps { text: string; query?: string }

// Side chats

/** One state vocabulary: a shape plus a word. busy = dot, needs = diamond, done = ring,
 *  queued = dashed ring, failed = square, idle = flat dot. */
export type StateName = 'busy' | 'needs' | 'warn' | 'done' | 'queued' | 'failed' | 'idle';
export interface StatePillProps { state: StateName; /** Overrides the default word ("Delivered", "Held 12:40"). */ label?: string; className?: string }

export interface Source { n?: number; title: ReactNode; meta?: ReactNode; href?: string }
export interface CiteProps { n: number; href?: string }
export interface CitedAnswerProps {
  author?: string; when?: string;
  /** What it read, e.g. a fold "Read 6 files in the diff". */
  trail?: ReactNode;
  /** Numbered source chips above the reply; Cite marks in the text point at them. */
  sources?: Source[];
  children: ReactNode;
  /** Shown after the text, e.g. a SuggestionCard. */
  after?: ReactNode;
  followUps?: string[];
  onFollowUp?: (text: string) => void;
  className?: string;
}

export interface SuggestionCardProps { label?: string; children: ReactNode; /** The buttons that do it. Nothing happens until one is pressed. */ actions?: ReactNode; className?: string }

export type BriefIntent = 'do' | 'context' | 'remember' | 'decide';
export interface BriefCardProps {
  /** Drafting in the side chat (editable fields; how it is sent is a Select beside Send in actions, never tabs) or sent (read-only, in the main conversation). */
  draft?: boolean;
  /** The side chat is still writing the draft: the card shows a Drafting pill at once. */
  pending?: boolean;
  intent?: BriefIntent;
  /** One line: what the coordinator should do. A field node while drafting. */
  ask: ReactNode;
  because?: ReactNode[];
  /** While drafting, a field in place of the because list. */
  becauseField?: ReactNode;
  open?: ReactNode;
  sources?: Source[];
  /** "Side chat · Resync slow clients · about PR #95". */
  from?: ReactNode;
  state?: StatePillProps;
  heading?: string; note?: ReactNode; footnote?: ReactNode;
  actions?: ReactNode;
  className?: string;
}

export interface QueuedNoteProps {
  state?: 'queued' | 'sending' | 'delivered' | 'failed';
  children: ReactNode;
  note?: ReactNode;
  onSendNow?: () => void; onEdit?: () => void; onCancel?: () => void;
  className?: string;
}

export interface StepRowProps { state: StateName; title: ReactNode; detail?: ReactNode; when?: string; className?: string }
export interface TrailProps { label?: string; steps: StepRowProps[]; className?: string }

export interface ChatRowProps {
  /** What the side chat is attached to; none for a standalone chat. */
  anchor?: 'decision' | 'issue' | 'pull-request' | 'worker' | 'artifact' | null;
  title: ReactNode; last?: ReactNode; when?: string; unread?: boolean; selected?: boolean; href?: string; className?: string;
}

export interface DiscussButtonProps { count?: number; label?: string; onClick?: () => void; className?: string }

// ---- Dispatch rules (README "Dispatch rules") ----

export interface PopoverProps {
  /** One element; it opens and closes the panel. */
  trigger: ReactNode;
  /** Names the dialog, e.g. "Candidate 2 in Trivial". */
  label: string;
  open?: boolean; onOpenChange?: (open: boolean) => void;
  /** Panel width in px (360). */
  width?: number; align?: 'start' | 'end';
  children: ReactNode; className?: string;
}

export interface CandidateChipProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'children'> {
  /** The harness mark. */
  mark?: ReactNode;
  /** The model, or the harness name when it uses its default model. */
  text: string;
  /** Set for a model id. */
  mono?: boolean;
  effort?: string | null;
  /** FloorTag, an account pool. */
  tags?: ReactNode[];
  /** 0-100: quota left, shown as a bar in a quota-balanced pool. */
  quotaLeft?: number | null;
  /** Why it can't run; a red mark with this as its tooltip. */
  problem?: string | null;
  /** Its editor is open. */
  open?: boolean;
  /** The test picked it. */
  chosen?: boolean;
}

export interface FloorTagProps { percent: number }

export interface CandidateSetProps {
  /** ordered: a chain with chevrons, tried left to right. pool: a dashed box, order doesn't matter. */
  mode: 'ordered' | 'pool';
  items: ReactNode[];
  /** The add button, last in the list. */
  add?: ReactNode;
  label: string;
  className?: string;
}

export interface ModelChoice { id: string; /** "default", "in your rules". */ note?: string }
export interface ModelPickerProps {
  /** "" is the harness default. */
  value?: string; defaultValue?: string; onChange?: (model: string) => void;
  /** The harness's known models; a value not here shows as custom. */
  choices: ModelChoice[];
  label: string; placeholder?: string;
  loading?: boolean;
  /** The list could not be read; Other still works. */
  error?: string | null;
  width?: number;
}

export interface HarnessTile { id: string; name: string; mark: ReactNode; /** "not installed". */ note?: string }
export interface CandidateFloor { scope: string; min_percent: number }
export interface CandidateEditorProps {
  /** Prefix of every control's name: "Candidate 2" gives "Candidate 2 harness". */
  label: string;
  title: ReactNode;
  harnesses: HarnessTile[]; harness: string; onHarness?: (id: string) => void;
  /** A ModelPicker, or a line saying the harness picks its own model. */
  model: ReactNode;
  efforts?: string[]; effort?: string | null; onEffort?: (effort: string | null) => void;
  pools?: string[]; pool?: string | null; onPool?: (pool: string | null) => void;
  /** null: no floor. */
  floor: CandidateFloor | null;
  /** [value, words], e.g. ["all_models", "All models"]. */
  scopes: [string, string][];
  onFloor?: (floor: CandidateFloor | null) => void;
  issues?: ReactNode;
  /** Ordered rules only; a pool has no order. */
  onMove?: { earlier?: () => void; later?: () => void };
  onRemove?: () => void;
  className?: string;
}

export interface QuarkLoaderProps {
  /** What is happening, as a present participle: "Waking Quark", "Getting Quark ready". */
  title: string;
  /** Lines shown one at a time under the title, 2.6s each; the last one stays. WAKING_LINES is the standard set. */
  lines?: string[];
  /** One quiet sentence under the bar: what is safe, or what happens next. */
  note?: string;
  /** The small one (72px, no bar) for a page or panel that is loading inside the app frame. */
  compact?: boolean;
  /** Covers the whole window, for a wait before the app frame exists. */
  overlay?: boolean;
  className?: string;
}
/** The one loading screen: the Quark mark tracing itself while three quarks orbit it. */
export declare function QuarkLoader(props: QuarkLoaderProps): JSX.Element;
export declare const WAKING_LINES: string[];

// Instance admin (the Quark Cloud Platform scope) and the fleet view.
export interface StatTileProps { label: string; value: ReactNode; /** One line that compares it to something. */ context?: ReactNode; /** Something that can run out, high or critical. */ level?: 'warn' | 'crit'; /** A Meter, under the context. */ children?: ReactNode; className?: string }
export declare function StatTile(p: StatTileProps): JSX.Element;
export interface MeterProps { /** 0-100; null when not known. */ percent: number | null; /** For screen readers: "Memory, node-a1". */ label: string; warnAt?: number; critAt?: number; compact?: boolean; className?: string }
export declare function Meter(p: MeterProps): JSX.Element;
export declare function meterLevel(percent: number, warnAt?: number, critAt?: number): 'ok' | 'warn' | 'crit';
export interface MenuItem { label: string; description?: string; lead?: ReactNode; trail?: ReactNode; current?: boolean; danger?: boolean; onSelect?: () => void }
export interface MenuProps { label: string; groups: { label?: string; items: MenuItem[] }[]; className?: string }
export declare function Menu(p: MenuProps): JSX.Element;
export interface ScopeMarkProps { /** The org's name; leave out for the Quark Cloud Platform. */ org?: string; size?: number; className?: string }
export declare function ScopeMark(p: ScopeMarkProps): JSX.Element;
export interface ScopeStripProps { /** This Quark Cloud's address. */ host?: string; children?: ReactNode }
export interface PersonMarkProps {
  /** Their full name, or their username when that is all there is. */
  name: string;
  /** Their GitHub username. */
  login?: string | null;
  /** The avatar_url GitHub gave at sign-in; used before the username. */
  avatarUrl?: string | null;
  size?: 18 | 24 | 40;
  /** Names the mark when no name stands beside it. Left out, the mark is decoration. */
  label?: string;
  className?: string;
}
/** A person's GitHub avatar wherever their full name appears; initials only while it loads or if it fails. */
export declare function PersonMark(p: PersonMarkProps): JSX.Element;
export declare function ScopeStrip(p: ScopeStripProps): JSX.Element;
export type AlarmState = 'needs' | 'busy' | 'warn' | 'done';
export interface AlarmRowProps { state: AlarmState; label?: string; title: string; where?: ReactNode; note?: ReactNode; since?: string; selected?: boolean; onOpen?: () => void }
export declare function AlarmRow(p: AlarmRowProps): JSX.Element;
export interface StackSegment { label: string; percent: number; group: number; detail?: string }
export declare const GROUP_FILL: string[];
export declare function StackBar(p: { segments: StackSegment[]; label: string }): JSX.Element;
export declare function GroupChip(p: { group: number; children: ReactNode }): JSX.Element;
export interface NodeCardProps { name: string; sub?: string; state: ReactNode; segments: StackSegment[]; memory: number | null; cpu: number | null; disk: number | null; chips?: ReactNode; note?: ReactNode; warn?: boolean; onOpen?: () => void }
export declare function NodeCard(p: NodeCardProps): JSX.Element;
export interface TreeCellProps { depth: number; /** undefined: no children. */ expanded?: boolean; onToggle?: () => void; name: ReactNode; sub?: ReactNode; strong?: boolean }
export declare function TreeCell(p: TreeCellProps): JSX.Element;
export interface ChartSeries { label: string; color: string; points: (number | null)[] }
export interface LineChartProps { series: ChartSeries[]; label: string; threshold?: number; from?: string; to?: string; height?: number }
export declare function LineChart(p: LineChartProps): JSX.Element;

// A runtime's live map: columns, chips and lines share one positioned box, mapWidth(columns) by mapHeight(rows).
export interface HostColumnProps { /** Its place from the left. */ index: number; /** The longest column's chip count: sets the height of all. */ rows: number; name: string; /** A StatePill. */ state: ReactNode; /** "24 GiB · node-a1". */ meta?: string; cpu: number | null; memory: number | null; /** "Coordinators", "Workers", "Last ran". */ heading: string; foot: ReactNode; look?: 'awake' | 'asleep' | 'trouble'; selected?: boolean; onOpen?: () => void; /** WorkerChips. */ children?: ReactNode }
export declare function HostColumn(p: HostColumnProps): JSX.Element;
export interface WorkerChipProps { /** Its place in the column, from 0. */ row: number; name: string; /** Index into GROUP_FILL: its project's color. */ group: number; /** A StatusDot. */ dot?: ReactNode; /** "Codex · needs a person". */ detail: string; /** Waits for a person: tinted. */ asks?: boolean; /** Not running now. */ faded?: boolean }
export declare function WorkerChip(p: WorkerChipProps): JSX.Element;
export interface MapLink { /** [column, row] of each end. */ from: [number, number]; to: [number, number]; group: number; /** Its machine is down or on its way. */ dashed?: boolean }
export declare function MapLinks(p: { links: MapLink[]; columns: number; rows: number }): JSX.Element;
export declare function mapWidth(columns: number): number;
export declare function mapHeight(rows: number): number;

// Agent work at a glance: the inbox, the recap, the dispatch queue and the cost waterfall.
export interface LaneProps { state: StateName; title: string; /** A number, or words: "1 failed · 9 done". */ count?: ReactNode; /** Shown with no children. */ empty?: ReactNode; /** Default true; false inside a panel that has a border. */ framed?: boolean; className?: string; /** LaneCards. */ children?: ReactNode }
export declare function Lane(p: LaneProps): JSX.Element;
export interface LaneCardProps { state: StateName; /** One or two words: Decision, Prompt, Failed. */ kind: string; /** When the lane mixes projects. */ project?: ReactNode; when?: ReactNode; title: ReactNode; detail?: ReactNode; href?: string; /** Buttons; one primary at most. */ actions?: ReactNode; error?: string | null; className?: string; /** Above the actions: a Trail of last steps. */ children?: ReactNode }
export declare function LaneCard(p: LaneCardProps): JSX.Element;
export interface SparkBar { n: number; /** The most important thing in the bar. */ state?: 'needs' | 'failed' | 'warn'; /** Its tooltip. */ label?: string }
export interface EventSparkProps { bars: SparkBar[]; /** For screen readers: "31 events, 1 failed". */ label: string; from?: string; to?: string; /** A dashed line and what it means. */ threshold?: { at: number; label: string }; /** Pixels, default 48. */ height?: number; className?: string }
export declare function EventSpark(p: EventSparkProps): JSX.Element;
export interface CostSegment { /** Its place in the CostKey. */ kind: number; value: number; /** Its tooltip. */ label: string }
export interface CostBarProps { segments: CostSegment[]; /** The whole. */ max: number; /** The sum of the steps before it. */ start?: number; /** As shown: "$1.84". */ value: ReactNode; /** For screen readers: "The brief, $1.84". */ label: string; className?: string }
export declare function CostBar(p: CostBarProps): JSX.Element;
export declare function CostKey(p: { kinds: { label: string; value?: ReactNode }[]; className?: string }): JSX.Element;
/** The fills kinds take, in order. */
export declare const COST_FILL: string[];
export interface Slot { /** The worker and its state: "Fix the parser, needs you". */ label: string; state: StateName; href?: string }
export interface SlotTrackProps { label: string; /** A harness mark. */ mark?: ReactNode; slots: Slot[]; /** Empty slots, only where a limit says how many. */ free?: number; /** Takes no new worker now; the note says why. */ held?: boolean; note?: ReactNode; className?: string }
export declare function SlotTrack(p: SlotTrackProps): JSX.Element;
