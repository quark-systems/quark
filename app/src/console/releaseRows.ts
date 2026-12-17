// Which Quark Cloud release a runtime runs, from the version it reports (crates/quark-build) and the release list.
import type { CloudRelease } from "./api";

/** The release whose build a runtime reports: the same version, or the same commit in its `g<hash>`. */
export function releaseOf(version: string | null | undefined, releases: CloudRelease[]): CloudRelease | null {
  if (!version) return null;
  const exact = releases.find((r) => r.version === version);
  if (exact) return exact;
  const hash = /(?:^|[+.])g([0-9a-f]{7,})/.exec(version)?.[1];
  return hash ? releases.find((r) => r.commit.startsWith(hash) || hash.startsWith(r.commit.slice(0, hash.length))) ?? null : null;
}

/** How many releases came after `r` (newest-first list); null when it isn't in the list. */
export function releasesBehind(r: CloudRelease | null, releases: CloudRelease[]): number | null {
  if (!r) return null;
  const i = releases.findIndex((x) => x.id === r.id);
  return i < 0 ? null : i;
}

/** The pull requests in every release after `from` up to the newest, newest first: what an upgrade brings. */
export function changesSince(from: CloudRelease | null, releases: CloudRelease[]): CloudRelease["changes"] {
  const i = from ? releases.findIndex((x) => x.id === from.id) : releases.length;
  return releases.slice(0, i < 0 ? releases.length : i).flatMap((r) => r.changes);
}

// The weekly update window is kept in UTC (a day, 0 = Sunday, and an hour) and shown in the person's own time. A
// "slot" is an hour of the UTC week: day * 24 + hour.
const SUNDAY = Date.UTC(2026, 11, 20); // a Sunday, 00:00 UTC
export const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/** Where a UTC slot falls in the person's own week: their day, minutes into it, and the time as they read it. */
export function localSlot(slot: number): { day: number; minutes: number; time: string } {
  const d = new Date(SUNDAY + slot * 3_600_000);
  return { day: d.getDay(), minutes: d.getHours() * 60 + d.getMinutes(), time: d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) };
}

/** The UTC slots that start on the person's own `day`, earliest first. */
export function slotsOnLocalDay(day: number): number[] {
  return Array.from({ length: 168 }, (_, s) => s).filter((s) => localSlot(s).day === day)
    .sort((a, b) => localSlot(a).minutes - localSlot(b).minutes);
}

/** The slot on the person's own `day` nearest to `minutes` into it: picking another day keeps the time. */
export function slotOnLocalDay(day: number, minutes: number): number {
  const on = slotsOnLocalDay(day);
  return on.reduce((best, s) => Math.abs(localSlot(s).minutes - minutes) < Math.abs(localSlot(best).minutes - minutes) ? s : best, on[0]);
}

/** "Sunday at 3:00 AM", in the person's own time. */
export function windowText(day: number, hour: number): string {
  const l = localSlot(day * 24 + hour);
  return `${DAYS[l.day]} at ${l.time}`;
}
