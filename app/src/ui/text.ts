// Small text rules the console parts share, kept apart from the components so they can be tested
// without a browser.

/** One or two capitals for a person or org: "Sam Rivera" gives SR, "mattsanchez" gives M. */
export function initials(name: string): string {
  const words = name.trim().replace(/^@/, "").split(/[\s._-]+/).filter(Boolean);
  if (!words.length) return "?";
  const first = [...words[0]][0] ?? "";
  const last = words.length > 1 ? [...words[words.length - 1]][0] ?? "" : "";
  return (first + last).toUpperCase();
}

/** A person's GitHub avatar at twice the drawn size, from the sign-in's avatar_url or else their username. */
export function avatarSrc(size: number, who: { avatarUrl?: string | null; login?: string | null }): string | null {
  const px = Math.round(size * 2);
  if (who.avatarUrl) {
    try {
      const u = new URL(who.avatarUrl);
      u.searchParams.set("s", String(px));
      return u.toString();
    } catch { return null; }
  }
  const login = who.login?.trim().replace(/^@/, "");
  return login && /^[A-Za-z0-9-]+$/.test(login) ? `https://github.com/${login}.png?size=${px}` : null;
}

/** Cuts the middle out of a long value so both ends stay readable: a link keeps its host and its tail. */
export function middleTruncate(value: string, max = 36): string {
  const chars = [...value];
  if (chars.length <= max || max < 5) return value;
  const tail = Math.max(2, Math.floor((max - 1) / 4));
  const head = max - 1 - tail;
  return chars.slice(0, head).join("") + "…" + chars.slice(-tail).join("");
}

/** Splits typed or pasted text into tokens at commas, semicolons and white space. */
export function splitTokens(text: string): string[] {
  return text.split(/[\s,;]+/).map((t) => t.trim()).filter(Boolean);
}

/** Adds tokens to a list, skipping ones already there (whatever their case). */
export function addTokens(have: string[], more: string[]): string[] {
  const seen = new Set(have.map((t) => t.toLowerCase()));
  const out = [...have];
  for (const t of more) {
    if (seen.has(t.toLowerCase())) continue;
    seen.add(t.toLowerCase());
    out.push(t);
  }
  return out;
}

/** What an invitation is addressed to: a GitHub username (with or without @), an email, or neither. */
export function inviteeKind(token: string): "github" | "email" | null {
  const t = token.trim();
  if (/^[^\s@]+@[^\s@.]+(\.[^\s@.]+)+$/.test(t)) return "email";
  // GitHub's own rule: letters, digits and single hyphens, not at either end, at most 39.
  if (/^@?[A-Za-z0-9](?:[A-Za-z0-9]|-(?=[A-Za-z0-9])){0,38}$/.test(t)) return "github";
  return null;
}

/** Whether a typed confirmation equals the name exactly, ignoring only the white space around it. */
export function typedMatches(typed: string, name: string): boolean {
  return name.trim().length > 0 && typed.trim() === name.trim();
}

/** How many of a setup list's steps are done, as "1 of 4 done" and a share from 0 to 1. */
export function setupProgress(states: ("done" | "current" | "todo")[]): { done: number; total: number; share: number; words: string } {
  const done = states.filter((s) => s === "done").length;
  const total = states.length;
  return { done, total, share: total ? done / total : 0, words: `${done} of ${total} done` };
}
