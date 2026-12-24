// What a worker's turns cost, as the rows of a waterfall: costliest first, each starting where the
// one above it ended, split by kind of token.
import type { CostPart, CostStep, ModelCost } from "./api";
import { firstLine } from "./decisions";

export type CostUnit = "usd" | "tokens";

/** The kinds, in the order bars and their key count them. */
export const KINDS = ["Output", "New input", "Cache writes", "Cache reads", "Not split"] as const;
const PARTS: ((m: ModelCost) => CostPart)[] = [(m) => m.output, (m) => m.fresh, (m) => m.cache_write, (m) => m.cache_read];

/** Each kind's amount in `m`, in the order of KINDS. Some agents give one figure for a whole call
 *  (Kiro's credits, Pi's own cost), which counts as not split. */
export function amounts(m: ModelCost, unit: CostUnit): number[] {
  if (unit === "tokens") return [...PARTS.map((p) => p(m).tokens), 0];
  const split = PARTS.map((p) => p(m).usd);
  if (split.every((v) => v == null)) return [0, 0, 0, 0, m.usd ?? 0];
  return [...split.map((v) => v ?? 0), 0];
}

const add = (a: number[], b: number[]) => a.map((n, i) => n + b[i]);
const NONE = [0, 0, 0, 0, 0];
const sum = (a: number[]) => a.reduce((n, v) => n + v, 0);

export interface CostRow {
  step: CostStep;
  /** What started the turn, for a person. */
  title: string;
  kinds: number[];
  total: number;
  /** The rows above it. */
  start: number;
}
export interface CostTable {
  rows: CostRow[];
  kinds: number[]; total: number;
  /** Tokens of models with no known price; they are missing from a `usd` table. */
  unpriced: number;
  models: { model: string; kinds: number[]; total: number }[];
}

export function costTable(steps: CostStep[], unit: CostUnit): CostTable {
  const byModel = new Map<string, number[]>();
  let unpriced = 0;
  const rows = steps.map((step) => {
    let kinds = NONE;
    for (const m of step.models) {
      const a = amounts(m, unit);
      kinds = add(kinds, a);
      byModel.set(m.model, add(byModel.get(m.model) ?? NONE, a));
      if (m.usd == null) unpriced += sum(amounts(m, "tokens"));
    }
    return { step, title: titleOf(step), kinds, total: sum(kinds), start: 0 };
  }).sort((a, b) => b.total - a.total || a.step.at.localeCompare(b.step.at));
  let start = 0;
  for (const r of rows) { r.start = start; start += r.total; }
  return {
    rows, total: start, unpriced, kinds: rows.reduce((k, r) => add(k, r.kinds), NONE),
    models: [...byModel].map(([model, kinds]) => ({ model, kinds, total: sum(kinds) })).sort((a, b) => b.total - a.total),
  };
}

function titleOf(s: CostStep): string {
  if (s.trigger === "brief") return "The brief";
  return (s.trigger === "message" && s.text && firstLine(s.text)) || "Carried on";
}
