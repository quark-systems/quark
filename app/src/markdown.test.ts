import { expect, test } from "vitest";
import { renderMarkdown } from "./markdown";

test("raw HTML shows as text, and a comment not at all", () => {
  expect(renderMarkdown("Hi\n\n<!-- quark:review-loop -->\n")).toBe("<p>Hi</p>\n");
  expect(renderMarkdown("<!-- a --><b>x</b>")).toContain("&lt;b&gt;x&lt;/b&gt;");
});

test("only whitespace and complete comments are hidden", () => {
  expect(renderMarkdown("<!-- a -->\n\n<!-- b -->\n")).toBe("");
  expect(renderMarkdown("  <!-- a -->  <!-- b -->  ")).toBe("");
  expect(renderMarkdown("<!---->")).toBe("");
});

test("text between comments, and unterminated comments, show escaped", () => {
  expect(renderMarkdown("<!--a--> text <!--b-->")).toContain("&lt;!--a--&gt; text &lt;!--b--&gt;");
  expect(renderMarkdown("<!-- never closed")).toContain("&lt;!-- never closed");
  expect(renderMarkdown("<!-- a --> trailing")).toContain("trailing");
});

test("a long run of comment markers finishes quickly", () => {
  const input = "<!--" + "--><!--".repeat(28) + "x";
  const start = performance.now();
  const html = renderMarkdown(input);
  expect(performance.now() - start).toBeLessThan(1000);
  expect(html).toContain("&lt;!--");
});
