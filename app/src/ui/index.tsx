// Shared UI parts for the shell. Every part here has an entry in the component catalogue
// (`catalogue.tsx`, shown at `#/catalogue`); build screens from these before adding new ones.
import React from "react";
import { Tone, TONE_LABEL } from "./tone";
import "./ui.css";

export { taskTone, TONE_LABEL } from "./tone";
export { DecisionCard, DecisionEvidence } from "./DecisionCard";
export { BeadMarkdown, BeadText } from "./BeadText";
export { ObjectRef } from "./ObjectRef";
export { ProjectLabel, ProjectMark, projectName } from "./ProjectLabel";
export type { ProjectLabelSize } from "./ProjectLabel";
export { ArtifactCard, KindMark, KIND_LABEL } from "./ArtifactCard";
export { Icon, ICON_NAMES } from "./Icon";
export type { IconName } from "./Icon";
export { SegmentedControl } from "./SegmentedControl";
export { ActivityLog, ActivityChip } from "./ActivityLog";
export type { ActivityLogItem, ActivityDot } from "./ActivityLog";
export { railFor } from "./activityRail";
export type { RailRow, RailInput } from "./activityRail";
export type { Segment } from "./SegmentedControl";
export type { DecisionCardSize } from "./DecisionCard";
export type { Tone } from "./tone";
export { ControlRow, Disclosure, Field, FieldError, FieldHint, Form, FormActions, FormError, OptionCards, Select, TextArea, TextInput, Toggle } from "./form";
export type { OptionCardChoice } from "./form";
export { FolderPicker } from "./FolderPicker";
export { QuarkLoader, WaitingForQuark, WAKING_LINES } from "./QuarkLoader";
export { ImagePreview } from "./ImagePreview";
export { AttachButton, AttachmentList } from "./Attachments";
export type { AttachmentChip } from "./Attachments";
export { UsageMeter } from "./UsageMeter";
export { Menu } from "./Menu";
export type { MenuGroup, MenuOption, MenuAction } from "./Menu";
export type { PreviewImage } from "./ImagePreview";
export { Button, ButtonLink, IconButton, buttonClass } from "./button";
export { controlClass } from "./form";
export { cx } from "./cx";
export { Fit, showFullTextWhenCut } from "./Fit";
export { Attribution } from "./Attribution";
export { AgentStarts, showableStarts, needsMorePages, STARTS_PAGE, MAX_PAGES, REREAD_DELAYS_MS } from "./AgentStarts";
export type { ButtonKind } from "./button";
export { FilterChip } from "./FilterChip";
export { Badge } from "./Badge";
export type { BadgeTone } from "./Badge";
export { SectionNav } from "./SectionNav";
export type { SectionNavItem } from "./SectionNav";
export { SearchBox } from "./SearchBox";
export type { SearchSuggestion } from "./SearchBox";
export { Highlight, SettingGroup, SettingRow } from "./SettingRow";
export { StatePill, StateShape, STATE_WORD } from "./StatePill";
export type { PillState } from "./StatePill";
export { StepRow, Trail } from "./StepRow";
export type { TrailItem } from "./StepRow";
export { Cite, CitedAnswer } from "./CitedAnswer";
export type { CiteSource } from "./CitedAnswer";
export { SuggestionCard } from "./SuggestionCard";
export { BriefCard, BRIEF_INTENTS } from "./BriefCard";
export type { BriefIntentValue } from "./BriefCard";
export { QueuedNote } from "./QueuedNote";
export type { QueuedState } from "./QueuedNote";
export { ChatRow } from "./ChatRow";
export type { ChatAnchorKind } from "./ChatRow";
export { DiscussButton } from "./DiscussButton";

/** A small round dot for one of the glossary's state words. Busy pulses with a halo. */
export function StatusDot({ tone, label }: { tone: Tone; label?: string }) {
  return <span className={"ui-dot " + tone} role="img" aria-label={label ?? TONE_LABEL[tone]} />;
}

/** A count in a pill; renders nothing for zero. Needs-you counts are violet, others neutral. */
export function CountBadge({ n, tone = "neutral", label }: { n: number; tone?: "needs-you" | "accent" | "neutral"; label?: string }) {
  if (!n) return null;
  return <span className={"ui-count " + tone} aria-label={label}>{n}</span>;
}

/** The small uppercase heading over a group of rows or a section of a page. */
export function SectionLabel({ children, right }: { children: React.ReactNode; right?: React.ReactNode }) {
  return <div className="ui-section-label"><span>{children}</span>{right}</div>;
}

/** A keyboard shortcut, e.g. `<Kbd keys="⌘J" />`. */
export function Kbd({ keys }: { keys: string }) {
  return <kbd className="ui-kbd">{keys}</kbd>;
}

/** A row in a list: a leading mark, a title with an optional second line, and trailing bits. */
export function Row({ href, current, lead, title, sub, trail, indent, dim, testid, onClick }: {
  href?: string; current?: boolean; lead?: React.ReactNode; title: React.ReactNode; sub?: React.ReactNode;
  trail?: React.ReactNode; indent?: boolean; dim?: boolean; testid?: string; onClick?: () => void;
}) {
  const cls = "ui-row" + (current ? " current" : "") + (indent ? " indent" : "") + (dim ? " dim" : "");
  const body = (
    <>
      {lead && <span className="ui-row-lead">{lead}</span>}
      <span className="ui-row-text">
        <span className="ui-row-title">{title}</span>
        {sub && <span className="ui-row-sub">{sub}</span>}
      </span>
      {trail}
    </>
  );
  return href
    ? <a className={cls} href={href} aria-current={current ? "page" : undefined} data-testid={testid} onClick={onClick}>{body}</a>
    : <button type="button" className={cls} data-testid={testid} onClick={onClick}>{body}</button>;
}

/** The coordinator's round "C" mark, styled apart from workers. */
export function CoordinatorMark({ size = 22 }: { size?: number }) {
  return <span className="ui-coord-mark" aria-hidden="true" style={{ width: size, height: size }}>C</span>;
}
export { Popover } from "./Popover";
export { CandidateChip, CandidateSet, FloorTag } from "./CandidateChip";
export type { CandidateChipProps } from "./CandidateChip";
export { CandidateEditor } from "./CandidateEditor";
export type { HarnessTile, CandidateFloor } from "./CandidateEditor";
export { ModelPicker } from "./ModelPicker";
export type { ModelChoice } from "./ModelPicker";
export { Dialog, Spinner } from "./Dialog";
export { Banner } from "./Banner";
export type { BannerTone } from "./Banner";
export { ToastProvider, useToast } from "./Toast";
export type { ToastOptions } from "./Toast";
export { PersonMark } from "./PersonMark";
export { ProductMark } from "./ProductMark";
export { AgentRow } from "./AgentRow";
export type { AgentRowProps, AgentMethod } from "./AgentRow";
export { SetupList } from "./SetupList";
export type { SetupStep } from "./SetupList";
export { SecretField } from "./SecretField";
export type { SecretState } from "./SecretField";
export { CopyField } from "./CopyField";
export { SecretBox } from "./SecretBox";
export { TokenInput } from "./TokenInput";
export { RolePicker, ROLES, roleLabel } from "./RolePicker";
export type { OrgRole } from "./RolePicker";
export { StatTile, UsageBar } from "./Stat";
export { EmptyState } from "./EmptyState";
export { addTokens, avatarSrc, initials, inviteeKind, middleTruncate, setupProgress, splitTokens, typedMatches } from "./text";
export { Drawer, Facts } from "./Drawer";
export { Meter, meterLevel } from "./Meter";
export type { MeterLevel } from "./Meter";
export { ScopeMark, ScopeStrip } from "./Scope";
export { AlarmRow } from "./AlarmRow";
export type { AlarmState } from "./AlarmRow";
export { StackBar, NodeCard, GroupChip, TreeCell, GROUP_FILL } from "./Fleet";
export type { StackSegment } from "./Fleet";
export { LineChart } from "./LineChart";
export type { ChartSeries } from "./LineChart";
export { HostColumn, WorkerChip, MapLinks, mapWidth, mapHeight } from "./RuntimeMap";
export type { MapLink } from "./RuntimeMap";
export { Lane, LaneCard } from "./Lane";
export { EventSpark } from "./EventSpark";
export type { SparkBar } from "./EventSpark";
export { CostBar, CostKey } from "./CostBar";
export type { CostSegment } from "./CostBar";
export { SlotTrack } from "./SlotTrack";
export type { Slot } from "./SlotTrack";
