import { describe, expect, it } from "vitest";
import { sanitizeEvent } from "./analytics";

const fake = "ZZSECRETVALUE123";
describe("sanitizeEvent", () => {
  it("patterns every address property, at both levels, including nested and $set", () => {
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({
        properties: {
          $current_url: `http://127.0.0.1:1421/?daemon=http://127.0.0.1:7392#/p/prj_9/work?x=${fake}`,
          $session_entry_url: `https://example.test/join/inv_${fake}?connection=daemon1`,
          $session_entry_pathname: `/join/inv_${fake}?connection=daemon1`,
          $initial_referrer: `https://example.test/v1/projects/prj_9/tasks/tsk_2?daemon=${fake}`,
          $referrer: `https://example.test/v1/projects/prj_9?x=1`,
          $pathname: `/v1/projects/prj_9/tasks/tsk_2/messages?x=${fake}`,
          $el_link: `https://example.test/join/inv_${fake}?connection=daemon1`,
          $set: { home: `https://example.test/p/prj_9?${fake}=1` },
          $set_once: { entry: `/v1/projects/prj_9?${fake}` },
          heatmap: { [`https://example.test/v1/projects/prj_9?${fake}`]: { clicks: 1 } },
          nested: [{ url: `https://example.test/join/inv_${fake}?connection=daemon1` }],
          screen: "work",
        },
      }, level);
      const text = JSON.stringify(e);
      expect(text).not.toContain(fake);
      expect(text).not.toContain("prj_9");
      expect(text).not.toContain("tsk_2");
      expect(text).not.toContain("connection=");
      expect(text).toContain("/v1/projects/:id/tasks/:id/messages");
    }
  });
  it("cleans addresses quoted inside exception text and stacks", () => {
    const e = sanitizeEvent({
      properties: {
        $error_message: `Failed fetching https://example.test/join/inv_${fake}?connection=daemon1 for prj_9`,
        $error_stack_trace: `at go (https://example.test/v1/projects/prj_9?daemon=${fake}:1:2)`,
        $error_source: `https://example.test/v1/projects/prj_9?x=${fake}`,
      },
    }, "content");
    const text = JSON.stringify(e);
    expect(text).not.toContain(fake);
    expect(text).not.toContain("inv_ZZSECRETVALUE123");
    expect(text).toContain("Failed fetching");
  });
  it("drops $title only below content", () => {
    expect(sanitizeEvent({ properties: { $title: "t" } }, "usage").properties).not.toHaveProperty("$title");
    expect(sanitizeEvent({ properties: { $title: "t" } }, "content").properties.$title).toBe("t");
  });
  it("leaves ordinary text alone", () => {
    expect(sanitizeEvent({ properties: { screen: "work", count: 3 } }, "usage").properties).toEqual({ screen: "work", count: 3 });
  });
});
