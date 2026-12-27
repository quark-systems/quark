import { expect, test } from "vitest";
import { renderMarkdown } from "./markdown";

test("raw HTML shows as text, and a comment not at all", () => {
  expect(renderMarkdown("Hi\n\n<!-- quark:review-loop -->\n")).toBe("<p>Hi</p>\n");
  expect(renderMarkdown("<!-- a --><b>x</b>")).toContain("&lt;b&gt;x&lt;/b&gt;");
});
