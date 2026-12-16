// What each telemetry level shares, in words, for the app's Privacy screen and the console
// (docs/configuration/telemetry.md). No imports, so the console can use it without the app.
export type TelemetryLevelName = "off" | "usage" | "content";

export const LEVELS: { value: TelemetryLevelName; label: string; description: string }[] = [
  { value: "off", label: "Off", description: "Nothing is shared." },
  { value: "usage", label: "Usage", description: "Which features you use, how screens are used with all text hidden, and AI usage: models, tokens, cost and timings. Never prompts, code, file paths or names." },
  { value: "content", label: "Usage and content", description: "Usage, plus prompts, agent replies and tool output, and screens with their text shown. Keys and passwords are always hidden." },
];

/** The level's label. */
export function levelLabel(l: string): string {
  return LEVELS.find((x) => x.value === l)?.label ?? l;
}
