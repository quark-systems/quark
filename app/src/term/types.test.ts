import { describe, expect, test } from "vitest";
import { SPINNER_FONT, TERM_FONT, withSpinnerFont } from "./types";

describe("withSpinnerFont", () => {
  test("puts the spinner font after the named fonts and before generic monospace", () => {
    expect(withSpinnerFont(TERM_FONT)).toBe(
      '"JetBrains Mono", "DejaVu Sans Mono", "Liberation Mono", "Noto Color Emoji", "Quark Spinner", monospace',
    );
    expect(withSpinnerFont('"JetBrains Mono", monospace')).toBe('"JetBrains Mono", "Quark Spinner", monospace');
  });

  test("appends it when there is no generic family", () => {
    expect(withSpinnerFont('"JetBrains Mono"')).toBe('"JetBrains Mono", "Quark Spinner"');
  });

  test("does not add it twice", () => {
    const once = withSpinnerFont(TERM_FONT);
    expect(withSpinnerFont(once)).toBe(once);
    expect(once.split(SPINNER_FONT)).toHaveLength(2);
  });
});
