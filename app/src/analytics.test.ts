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
  it("patterns any scheme's address, in values, in text, and as a heatmap key", () => {
    const e = sanitizeEvent({
      properties: {
        $current_url: "tauri://localhost/?connection=ZZC#/p/prj_ZZ/work",
        $session_entry_url: "ws://example.test/v1/projects/prj_9?daemon=ZZD",
        note: "opened tauri://localhost/?connection=ZZC#/p/prj_ZZ/work and failed",
        heatmap: { "tauri://localhost/?connection=ZZC#/p/prj_ZZ/work": [{ x: 1 }], "https://example.test/?connection=ZZC": [{ x: 2 }] },
      },
    }, "content");
    const text = JSON.stringify(e);
    expect(text).not.toContain("ZZC");
    expect(text).not.toContain("prj_ZZ");
    expect(text).not.toContain("connection=");
    expect(text).toContain("tauri://localhost/#/p/:project/work");
  });
  it("joins heatmap data when two keys become the same pattern", () => {
    const e = sanitizeEvent({ properties: { $heatmap_data: { "#/p/ZZ/work": [{ x: 1 }], "#/p/YY/work": [{ x: 2 }] } } }, "content");
    expect(e.properties.$heatmap_data).toEqual({ "#/p/:project/work": [{ x: 1 }, { x: 2 }] });
  });
  it("keeps the route pattern in the hash of $current_url", () => {
    const e = sanitizeEvent({ properties: { $current_url: "http://127.0.0.1:1421/?daemon=ZZD#/p/prj_9/work" } }, "usage");
    expect(e.properties.$current_url).toBe("http://127.0.0.1:1421/#/p/:project/work");
  });
  it("keeps a built file's name, line and column in exception text", () => {
    const e = sanitizeEvent({ properties: { $error_stack_trace: "at go (https://example.test/assets/index-Bx12Ab9Z.js:10:2222)" } }, "content");
    expect(JSON.stringify(e)).toContain("https://example.test/assets/index-Bx12Ab9Z.js:10:2222");
    const other = sanitizeEvent({ properties: { $error_stack_trace: "at go (https://example.test/v1/projects/prj_9?x=1:10:2)" } }, "content");
    expect(JSON.stringify(other)).not.toContain("prj_9");
  });
  it("leaves ordinary text alone", () => {
    expect(sanitizeEvent({ properties: { screen: "work", count: 3 } }, "usage").properties).toEqual({ screen: "work", count: 3 });
  });
});
