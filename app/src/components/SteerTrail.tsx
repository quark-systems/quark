// Above a worker's message box: messages still waiting for it, each with a way to take it back, and
// how far the last one it got has come (sent, read, answered), with the earlier ones a click away.
import { useState } from "react";
import { api, TaskMessage } from "../api";
import { reached, sent, trailOf, waiting } from "../steering";
import { Button, Fit, QueuedNote, StateShape, Trail } from "../ui";
import { ago, errText } from "../util";

/** How many earlier messages the open list shows. */
const SHOWN = 5;

export function SteerTrail({ taskId, messages, why, reload }: {
  taskId: string; messages: TaskMessage[];
  /** Why a waiting message waits. */
  why: string;
  reload: () => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const queued = waiting(messages), had = sent(messages);
  const last = had[had.length - 1];
  if (!queued.length && !last) return null;
  const takeBack = async (m: TaskMessage) => {
    setError(null);
    try { await api.withdrawMessage(taskId, m.id); } catch (e) { setError(errText(e)); }
    await reload();
  };
  const at = last && reached(last);
  return (
    <div className="flex min-w-0 flex-col gap-2 px-2.5 pt-1 pb-2 font-sans" data-testid="steer-trail">
      {last && at && (
        <div className="flex min-w-0 flex-col gap-2">
          <div className="flex min-w-0 items-center gap-2 text-s text-dim">
            <StateShape state={last.status === "answered" ? "done" : "busy"} />
            <span className="flex-none text-fg" aria-live="polite" data-testid="steer-status">{at.word}{at.at ? ` ${ago(at.at)}` : ""}</span>
            <Fit className="min-w-0 flex-1">{last.text}</Fit>
            <Button kind="quiet" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide" : had.length > 1 ? `All ${had.length} messages` : "Details"}</Button>
          </div>
          {open && (
            <ol className="m-0 flex max-h-[240px] list-none flex-col gap-3 overflow-auto p-0" data-testid="steer-messages" tabIndex={0} aria-label="Messages to this worker">
              {had.slice(-SHOWN).reverse().map((m) => (
                <li key={m.id} className="flex min-w-0 flex-col gap-1.5">
                  <Fit as="div" lines={3} className="text-control text-fg">{m.text}</Fit>
                  <Trail steps={trailOf(m)} />
                </li>
              ))}
            </ol>
          )}
        </div>
      )}
      {queued.map((m) => (
        <QueuedNote key={m.id} note={why} testid="steer-queued" onCancel={() => void takeBack(m)}>
          <Fit as="div" lines={3}>{m.text}</Fit>
        </QueuedNote>
      ))}
      {error && <p role="alert" className="m-0 text-s text-danger-fg wrap-anywhere">{error}</p>}
    </div>
  );
}
