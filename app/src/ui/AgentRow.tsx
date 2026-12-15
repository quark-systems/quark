// One coding agent as a row: the vendor's own mark, its name, one status line, and the controls
// for whoever is looking. The same row serves the admin's Agents page (which ways to sign in, and
// on or off), a person's own list (connect, disconnect, reconnect) and agents that are not
// offered yet. The status line says how the agent is connected and never shows any part of a key.
import React from "react";
import { HarnessLogo } from "../components/WorkerCard/HarnessLogo";
import { harnessMark } from "../components/WorkerCard/harnessMarks";
import { Badge } from "./Badge";
import { Button } from "./button";
import { cx } from "./cx";
import { Toggle } from "./form";
import { StatePill } from "./StatePill";

/** A way to sign in to an agent that the org may allow: subscription, API key. */
export interface AgentMethod {
  id: string;
  label: string;
  checked: boolean;
  /** Why it can't be chosen here ("Not on Quark Cloud yet"). Shown disabled with this as its tooltip, never hidden. */
  unavailable?: string;
}

type Mode =
  /** The org's switch for this agent and the ways people may sign in. */
  | { mode: "admin"; on: boolean; onToggle: (on: boolean) => void; methods?: AgentMethod[]; onMethodChange?: (id: string, checked: boolean) => void; busy?: boolean }
  /** A person's own connection. */
  /** `here`: it works, but the sign-in is kept only where the person is looking (one runtime), not with their account; `onConnect` saves it there. */
  | { mode: "person"; state: "none" | "connected" | "broken" | "here"; onConnect: () => void; onDisconnect: () => void; busy?: boolean }
  /** Listed but not offered yet. */
  | { mode: "coming"; note?: string };

export type AgentRowProps = Mode & {
  /** The agent's id, as the daemon names it: claude-code, codex, bob. */
  harness: string;
  /** Its name, when it differs from the built-in one. */
  name?: string;
  /** One line: who makes it and how many people use it, or how this person is connected. */
  status: React.ReactNode;
  testid?: string;
};

function MethodCheck({ agent, method, last, disabled, onChange }: { agent: string; method: AgentMethod; last: boolean; disabled?: boolean; onChange: (checked: boolean) => void }) {
  const off = disabled || !!method.unavailable || last;
  const why = method.unavailable ?? (last ? "Keep at least one way to sign in." : undefined);
  return (
    <button type="button" role="checkbox" aria-checked={method.checked} aria-disabled={off || undefined} title={why}
      aria-label={`${agent}: allow ${method.label}`} data-testid={`agent-method-${method.id}`}
      onClick={() => { if (!off) onChange(!method.checked); }}
      className={cx("inline-flex h-[26px] flex-none items-center gap-1.5 rounded-s border border-line-2 bg-transparent py-0 pr-2 pl-1.5 font-sans text-s text-fg",
        "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent", off ? "cursor-default" : "cursor-pointer", (disabled || method.unavailable) && "opacity-50")}>
      <span aria-hidden="true" className={cx("grid size-3.5 flex-none place-items-center rounded-[3px] border", method.checked ? "border-accent bg-accent text-on-tone" : "border-line-2 bg-surface-1")}>
        {method.checked && <svg width="10" height="10" viewBox="0 0 12 12"><path d="M2.5 6.5 5 9l4.5-6" fill="none" stroke="currentColor" strokeWidth="1.8" /></svg>}
      </span>
      {method.label}
    </button>
  );
}

export function AgentRow(props: AgentRowProps) {
  const { harness, status, testid } = props;
  const name = props.name ?? harnessMark(harness).name;
  const coming = props.mode === "coming";
  const checked = props.mode === "admin" ? (props.methods ?? []).filter((m) => m.checked).length : 0;
  return (
    <div data-testid={testid ?? `agent-row-${harness}`} data-mode={props.mode} aria-disabled={coming || undefined}
      className="flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5 font-sans text-control text-fg">
      <span className={cx("grid size-7 flex-none place-items-center", coming && "opacity-55")}><HarnessLogo harness={harness} size={22} title="" /></span>
      <div className="flex min-w-[160px] flex-1 flex-col">
        <span className={cx("truncate font-semibold", coming && "opacity-55")}>{name}</span>
        <span className="text-s text-dim wrap-anywhere">{status}</span>
      </div>
      {props.mode === "admin" && (
        <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">
          {props.on && props.methods?.map((m) => (
            <MethodCheck key={m.id} agent={name} method={m} last={m.checked && checked === 1} disabled={props.busy}
              onChange={(c) => props.onMethodChange?.(m.id, c)} />
          ))}
          <span className="inline-flex min-w-16 items-center justify-end gap-2 text-s text-fg">
            <Toggle checked={props.on} onCheckedChange={props.onToggle} disabled={props.busy} label={`Allow ${name}`} testid={`agent-switch-${harness}`} />
            <span aria-hidden="true" className="w-5">{props.on ? "On" : "Off"}</span>
          </span>
        </div>
      )}
      {props.mode === "person" && (
        <div className="ml-auto flex flex-none items-center gap-2">
          {(props.state === "connected" || props.state === "here") && <StatePill state="done" label="Connected" />}
          {props.state === "broken" && <StatePill state="failed" label="Needs you" />}
          {props.state === "connected"
            ? <Button kind="quiet" disabled={props.busy} onClick={props.onDisconnect} aria-label={`Disconnect ${name}`}>Disconnect</Button>
            : props.state === "here"
              ? <Button kind="secondary" disabled={props.busy} onClick={props.onConnect} aria-label={`Save ${name} to your account`}>Save to your account</Button>
              : <Button kind={props.state === "broken" ? "primary" : "secondary"} disabled={props.busy} onClick={props.onConnect}
                  aria-label={`${props.state === "broken" ? "Reconnect" : "Connect"} ${name}`}>{props.state === "broken" ? "Reconnect" : "Connect"}</Button>}
        </div>
      )}
      {props.mode === "coming" && <Badge>{props.note ?? "Coming"}</Badge>}
    </div>
  );
}
