// Everything about one dispatch candidate in one panel (docs/design-system: CandidateEditor):
// the harness as tiles with their marks, the model, the effort, the account pool and the quota
// floor, then moving and removing it. It shows in a Popover from the candidate's chip. Labels
// read "<label> harness", "<label> model" and so on, so a screen reader and a test can tell
// candidates apart.
import React from "react";
import { RadioGroup } from "radix-ui";
import { Button } from "./button";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { SegmentedControl } from "./SegmentedControl";
import { Select, TextInput, Toggle } from "./form";

export interface HarnessTile { id: string; name: string; mark: React.ReactNode; note?: string }
export interface CandidateFloor { scope: string; min_percent: number }

export function CandidateEditor({
  label, title, harnesses, harness, onHarness, model, efforts, effort, onEffort, pools, pool, onPool,
  floor, scopes, onFloor, noQuota, onNoQuota, warning, issues, onMove, onRemove, removeLabel = "Remove",
}: {
  /** Names the controls: "Candidate 2" gives "Candidate 2 harness". */
  label: string;
  /** The panel's heading, e.g. "Candidate 2 in Trivial". */
  title: string;
  harnesses: HarnessTile[];
  harness: string;
  onHarness: (id: string) => void;
  /** The model control (a ModelPicker), or a line saying the harness picks its own. */
  model: React.ReactNode;
  /** The harness's effort levels; none hides the control. */
  efforts: string[];
  effort: string | null;
  onEffort: (e: string | null) => void;
  /** Account pools for this harness; none hides the control. */
  pools: string[];
  pool: string | null;
  onPool: (p: string | null) => void;
  floor: CandidateFloor | null;
  /** Quota scopes, value and words. */
  scopes: [string, string][];
  onFloor: (f: CandidateFloor | null) => void;
  /** Marked as having no quota to check (`pricing: "budget"`). */
  noQuota: boolean;
  onNoQuota: (on: boolean) => void;
  /** Why dispatch can never choose this candidate, with the fix beside it. */
  warning?: string | null;
  /** Errors and warnings from the harness, already rendered. */
  issues?: React.ReactNode;
  /** Earlier (-1) or later (+1) in an ordered rule; absent in a pool. */
  onMove?: { earlier?: () => void; later?: () => void };
  onRemove: () => void;
  removeLabel?: string;
}) {
  const lc = label.toLowerCase();
  const scopeList = floor && !scopes.some(([v]) => v === floor.scope) ? [...scopes, [floor.scope, floor.scope] as [string, string]] : scopes;
  return (
    <div className="flex flex-col gap-3" data-testid="candidate-editor">
      <div className="font-sans text-m font-semibold text-fg wrap-anywhere">{title}</div>

      <div className="flex flex-col gap-1.5">
        <span className="font-sans text-s font-medium text-dim" id={`${label}-harness`}>Harness</span>
        <RadioGroup.Root value={harness} onValueChange={onHarness} aria-label={`${label} harness`}
          className="grid grid-cols-[repeat(auto-fill,minmax(72px,1fr))] gap-1.5">
          {harnesses.map((h) => (
            <RadioGroup.Item key={h.id} value={h.id} aria-label={h.note ? `${h.name} (${h.note})` : h.name} title={h.note ? `${h.name} (${h.note})` : h.name}
              className={cx(
                "flex min-h-14 min-w-0 cursor-pointer flex-col items-center justify-center gap-1 rounded-m border bg-surface-1 px-1 py-1.5 font-sans text-s leading-tight text-fg",
                "hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent",
                "data-[state=checked]:border-accent data-[state=checked]:bg-selection-strong border-line-2",
              )}>
              <span className="inline-flex">{h.mark}</span>
              <span className="line-clamp-2 w-full text-center wrap-break-word">{h.name}</span>
            </RadioGroup.Item>
          ))}
        </RadioGroup.Root>
      </div>

      <div className="flex flex-col gap-1.5">
        <span className="font-sans text-s font-medium text-dim">Model</span>
        {model}
      </div>

      {efforts.length > 0 && (
        <div className="flex flex-col gap-1.5">
          <span className="font-sans text-s font-medium text-dim">Effort</span>
          <SegmentedControl label={`${label} effort`} value={effort ?? ""} stretch testid={`${lc.replace(/\s+/g, "-")}-effort`}
            onChange={(v) => onEffort(v || null)}
            segments={[{ value: "", label: "Default" }, ...[...new Set([...efforts, ...(effort ? [effort] : [])])].map((e) => ({ value: e, label: e }))]} />
        </div>
      )}

      {pools.length > 0 && (
        <div className="flex flex-col gap-1.5">
          <span className="font-sans text-s font-medium text-dim">Account</span>
          <Select value={pool ?? ""} aria-label={`${label} account pool`} onValueChange={(v) => onPool(v || null)}>
            <option value="">Default account</option>
            {[...new Set([...pools, ...(pool ? [pool] : [])])].map((p) => <option key={p} value={p}>Pool: {p}</option>)}
          </Select>
        </div>
      )}

      <div className="flex flex-col gap-2 border-t border-line pt-3">
        <div className="flex items-center gap-3">
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="font-sans text-control font-medium text-fg">Skip when quota is low</span>
            <span className="font-sans text-s text-dim">Try the next candidate instead.</span>
          </span>
          <Toggle label={`${label} quota floor`} checked={!!floor} testid="candidate-floor-toggle"
            onCheckedChange={(on) => onFloor(on ? { scope: "all_models", min_percent: 15 } : null)} />
        </div>
        {floor && (
          <div className="grid grid-cols-[minmax(0,1fr)_88px] items-end gap-2" data-testid="dispatch-floor">
            <label className="flex min-w-0 flex-col gap-1.5">
              <span className="font-sans text-s font-medium text-dim">When quota left for</span>
              <Select value={floor.scope} aria-label={`${label} floor scope`} onValueChange={(scope) => onFloor({ ...floor, scope })}>
                {scopeList.map(([v, words]) => <option key={v} value={v}>{words}</option>)}
              </Select>
            </label>
            <label className="flex min-w-0 flex-col gap-1.5">
              <span className="font-sans text-s font-medium text-dim">is below %</span>
              <TextInput mono inputMode="numeric" value={floor.min_percent} aria-label={`${label} floor percent`}
                onChange={(e) => onFloor({ ...floor, min_percent: Math.min(100, Math.max(0, Number(e.target.value) || 0)) })} />
            </label>
          </div>
        )}
      </div>

      <div className="flex flex-col gap-2 border-t border-line pt-3">
        {warning && <div role="alert" data-testid="candidate-no-quota-warning" className="font-sans text-s text-red">{warning}</div>}
        <div className="flex items-center gap-3">
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="font-sans text-control font-medium text-fg">No quota to check</span>
            <span className="font-sans text-s text-dim">For a provider Quark cannot read quota for: dispatch keeps this candidate instead of skipping it.</span>
          </span>
          <Toggle label={`${label} no quota to check`} checked={noQuota} testid="candidate-no-quota-toggle"
            onCheckedChange={onNoQuota} />
        </div>
      </div>

      {issues}

      <div className="flex flex-wrap items-center gap-1.5 border-t border-line pt-3">
        {onMove && <>
          <Button kind="quiet" disabled={!onMove.earlier} onClick={onMove.earlier} aria-label={`Move ${lc} earlier`}><Icon name="arrow-up" /> Earlier</Button>
          <Button kind="quiet" disabled={!onMove.later} onClick={onMove.later} aria-label={`Move ${lc} later`}><Icon name="arrow-down" /> Later</Button>
        </>}
        <span className="flex-1" />
        <Button kind="quiet" onClick={onRemove} aria-label={`Remove ${lc}`}><Icon name="close" /> {removeLabel}</Button>
      </div>
    </div>
  );
}
