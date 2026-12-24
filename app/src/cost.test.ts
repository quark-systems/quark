import { describe, expect, it } from "vitest";
import type { CostStep, ModelCost } from "./api";
import { costTable } from "./cost";

const part = (tokens: number, usd?: number) => ({ tokens, usd });
const model = (m: Partial<ModelCost>): ModelCost =>
  ({ model: "claude-sonnet-5-5", calls: 1, fresh: part(0, 0), cache_write: part(0, 0), cache_read: part(0, 0), output: part(0, 0), usd: 0, ...m });
const step = (id: string, trigger: CostStep["trigger"], models: ModelCost[], text?: string): CostStep => ({ id, at: `2026-12-24T0${id}:00:00Z`, trigger, text, models });

const STEPS = [
  step("1", "brief", [model({ fresh: part(100, 1), output: part(10, 2), usd: 3 })]),
  step("2", "message", [model({ output: part(20, 4), cache_read: part(900, 1), usd: 5 }), model({ model: "kiro", fresh: part(0), cache_write: part(0), cache_read: part(0), output: part(0), usd: 0.5 })], "Use the new parser\nand test it"),
  step("3", "other", [model({ model: "mystery", fresh: part(40), cache_write: part(0), cache_read: part(0), output: part(5), usd: null })]),
];

describe("costTable", () => {
  it("puts the costliest turn first, each starting where the last ended", () => {
    const t = costTable(STEPS, "usd");
    expect(t.rows.map((r) => [r.title, r.start, r.total])).toEqual([["Use the new parser", 0, 5.5], ["The brief", 5.5, 3], ["Carried on", 8.5, 0]]);
    expect(t.total).toBe(8.5);
    // Output, new input, cache writes, cache reads, and one figure for a whole call.
    expect(t.kinds).toEqual([6, 1, 0, 1, 0.5]);
  });

  it("says how many tokens have no price, and counts them in tokens", () => {
    expect(costTable(STEPS, "usd").unpriced).toBe(45);
    const t = costTable(STEPS, "tokens");
    expect(t.total).toBe(110 + 920 + 45);
    expect(t.models.map((m) => m.model)).toEqual(["claude-sonnet-5-5", "mystery", "kiro"]);
  });
});
