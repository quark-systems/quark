// What the Usage page says, worked out apart from the screen so it is tested on its own
// (usageRows.test.ts): amounts in words, the comparison with last month, the last days as bars,
// and the month as a CSV file.
import type { Usage } from "./api";

/** Bytes as people read storage: "38 GiB", "512 MiB". */
export function gib(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined) return "—";
  const g = bytes / 2 ** 30;
  if (g >= 10) return `${Math.round(g)} GiB`;
  if (g >= 1) return `${g.toFixed(1).replace(/\.0$/, "")} GiB`;
  return `${Math.max(bytes > 0 ? 1 : 0, Math.round(bytes / 2 ** 20))} MiB`;
}

/** The month usage covers, by name: "December 2026". */
export function monthLabel(from: string): string {
  return new Date(`${from.slice(0, 10)}T00:00:00Z`).toLocaleString(undefined, { month: "long", year: "numeric", timeZone: "UTC" });
}

/** This month against last month up to the same moment: "12% more than November at this point". Null when there is nothing to compare with. */
export function compare(now: number, before: number | null | undefined, from: string): string | null {
  if (before === null || before === undefined || before <= 0) return null;
  const d = new Date(`${from.slice(0, 10)}T00:00:00Z`);
  d.setUTCMonth(d.getUTCMonth() - 1);
  const last = d.toLocaleString(undefined, { month: "long", timeZone: "UTC" });
  const pct = Math.round(((now - before) / before) * 100);
  if (pct === 0) return `The same as ${last} at this point`;
  return `${Math.abs(pct)}% ${pct > 0 ? "more" : "less"} than ${last} at this point`;
}

/** A runtime's awake hours on each of the `n` days up to `today` (UTC), oldest first; days it slept through are 0. */
export function lastDays(usage: Usage | null, id: string, today: Date, n = 14): { day: string; hours: number }[] {
  const by = new Map((usage?.clusters[id]?.days ?? []).map((d) => [d.day, d.hours]));
  const out: { day: string; hours: number }[] = [];
  for (let i = n - 1; i >= 0; i--) {
    const d = new Date(Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate() - i));
    const k = d.toISOString().slice(0, 10);
    out.push({ day: k, hours: by.get(k) ?? 0 });
  }
  return out;
}

export interface UsageCsvRow { person: string; login: string; state: string; hours: number; projects: number; storageBytes?: number | null; lastAwake: string | null; id: string }

const cell = (v: string | number) => {
  // A value that a spreadsheet would run as a formula is kept as text.
  const s = typeof v === "string" && /^[=+\-@]/.test(v) ? `'${v}` : String(v);
  return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
};

/** The month's usage by person as CSV, one runtime a row. */
export function usageCsv(rows: UsageCsvRow[]): string {
  const storage = rows.some((r) => typeof r.storageBytes === "number");
  const head = ["Person", "GitHub", "Runtime", "Awake hours", "Projects", ...(storage ? ["Storage GiB"] : []), "Last awake", "Runtime ID"];
  const lines = rows.map((r) => [r.person, r.login, r.state, r.hours.toFixed(1), r.projects,
    ...(storage ? [typeof r.storageBytes === "number" ? (r.storageBytes / 2 ** 30).toFixed(1) : ""] : []), r.lastAwake ?? "", r.id].map(cell).join(","));
  return [head.join(","), ...lines].join("\n") + "\n";
}
