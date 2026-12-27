// What a worker cost, as a waterfall of its turns: costliest first, each named by the message that
// started it and split by kind of token, in dollars or tokens. It reads the agents' own logs, which
// say what each turn used and not what each tool did, and the panel says so.
import { useEffect, useState } from "react";
import { api, NotAvailable, TaskCost } from "../api";
import { costTable, CostUnit, KINDS } from "../cost";
import { tokens, usd } from "../money";
import { Button, CostBar, CostKey, EmptyState, Fit, SegmentedControl } from "../ui";
import { ago, errText } from "../util";
import { Unavailable } from "./Unavailable";

const SHOWN = 10;

/** `tick` reads it again when it changes: the worker did something. */
export function CostPanel({ taskId, tick }: { taskId: string; tick?: unknown }) {
  const [cost, setCost] = useState<TaskCost | null>(null);
  const [problem, setProblem] = useState<"unavailable" | string | null>(null);
  const [unit, setUnit] = useState<CostUnit>("usd");
  const [all, setAll] = useState(false);
  useEffect(() => {
    let live = true;
    api.taskCost(taskId).then((c) => { if (live) { setCost(c); setProblem(null); } })
      .catch((e) => { if (live) setProblem(e instanceof NotAvailable ? "unavailable" : errText(e)); });
    return () => { live = false; };
  }, [taskId, tick]);

  if (problem === "unavailable") return <Unavailable what="What a worker cost" endpoint={`GET /v1/tasks/${taskId}/cost`} />;
  if (problem && !cost) return <div className="form-error" role="alert">{problem}</div>;
  if (!cost) return <div className="empty">Loading…</div>;
  if (!cost.steps.length) {
    return <EmptyState title="No costs yet">A turn shows here once it has ended and its agent has written down what it used.</EmptyState>;
  }
  const show = unit === "usd" ? usd : tokens;
  const t = costTable(cost.steps, unit);
  const rows = all ? t.rows : t.rows.slice(0, SHOWN);
  const segments = (kinds: number[]) => kinds.map((value, kind) => ({ kind, value, label: `${KINDS[kind]}, ${show(value)}` }));
  const kinds = KINDS.map((label, i) => ({ label, value: show(t.kinds[i]) })).filter((_, i) => i < 4 || t.kinds[i] > 0);
  return (
    <div className="flex min-w-0 flex-col gap-4 p-4 font-sans text-control" data-testid="cost-panel">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <span className="text-[22px] leading-[1.3] font-semibold text-fg tabular-nums" data-testid="cost-total">{show(t.total)}</span>
        <span className="text-s text-dim">over {t.rows.length === 1 ? "1 turn" : `${t.rows.length} turns`}, costliest first</span>
        <span className="flex-1" />
        <SegmentedControl size="sm" label="Show as" value={unit} onChange={setUnit} testid="cost-unit"
          segments={[{ value: "usd", label: "Cost" }, { value: "tokens", label: "Tokens" }]} />
      </div>
      <CostKey kinds={kinds} />
      <ol className="m-0 flex min-w-0 list-none flex-col gap-3 p-0">
        {rows.map((r) => (
          <li key={r.step.id} className="flex min-w-0 flex-col gap-1" data-testid="cost-step">
            <div className="flex min-w-0 items-baseline gap-2">
              <Fit className="min-w-0 flex-1 text-fg">{r.title}</Fit>
              <span className="flex-none text-s text-dim">{ago(r.step.at)}</span>
            </div>
            <CostBar segments={segments(r.kinds)} max={t.total} start={r.start} value={show(r.total)} label={`${r.title}, ${show(r.total)}`} />
          </li>
        ))}
      </ol>
      {t.rows.length > SHOWN && <Button kind="quiet" className="self-start" onClick={() => setAll(!all)}>{all ? "Show fewer" : `Show ${t.rows.length - SHOWN} more turns`}</Button>}
      {t.models.length > 1 && (
        <section className="flex min-w-0 flex-col gap-2" aria-label="By model" data-testid="cost-models">
          <h3 className="m-0 text-xs font-semibold tracking-[0.04em] text-faint uppercase">By model</h3>
          {t.models.map((m) => (
            <div key={m.model} className="flex min-w-0 flex-col gap-1">
              <Fit className="font-mono text-s text-fg">{m.model || "unknown model"}</Fit>
              <CostBar segments={segments(m.kinds)} max={t.total} value={show(m.total)} label={`${m.model || "unknown model"}, ${show(m.total)}`} />
            </div>
          ))}
        </section>
      )}
      <p className="m-0 text-s text-dim">
        {unit === "usd" && t.unpriced > 0 && <>{tokens(t.unpriced)} tokens are from models with no known price and are not in the cost. </>}
        Costs are at API list price, or the agent's own figure, so work under a subscription shows what it would cost through the API.
        Agents record what each turn used, not what each tool did.
      </p>
      {problem && <p role="alert" className="m-0 text-s text-danger-fg">{problem}</p>}
    </div>
  );
}
