import { describe, expect, it } from "vitest";
import { apiPattern, sanitizeEvent, urlPattern } from "./analytics";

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
    expect(JSON.stringify(e)).toContain("https://self-hosted/assets/index-Bx12Ab9Z.js:10:2222");
    const other = sanitizeEvent({ properties: { $error_stack_trace: "at go (https://example.test/v1/projects/prj_9?x=1:10:2)" } }, "content");
    expect(JSON.stringify(other)).not.toContain("prj_9");
  });
  it("leaves ordinary text alone", () => {
    expect(sanitizeEvent({ properties: { screen: "work", count: 3 } }, "usage").properties).toEqual({ screen: "work", count: 3 });
  });
  it("replaces every host but the person's own, port included, in addresses", () => {
    expect(urlPattern("https://quark.example.test:8443/v1/projects/prj_9?x=1#/p/prj_9/work"))
      .toBe("https://self-hosted/v1/projects/:id#/p/:project/work");
    expect(urlPattern("http://127.0.0.1:1421/#/p/prj_9/work")).toBe("http://127.0.0.1:1421/#/p/:project/work");
    expect(urlPattern("http://[::1]:1421/#/p/prj_9/work")).toBe("http://[::1]:1421/#/p/:project/work");
    expect(urlPattern("http://tauri.localhost:1421/#/p/prj_9/work")).toBe("http://tauri.localhost:1421/#/p/:project/work");
    expect(urlPattern("tauri://localhost/?connection=ZZ#/p/prj_9/work")).toBe("tauri://localhost/#/p/:project/work");
  });
  it("replaces bare host fields, keeping $direct and local hosts", () => {
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({
        properties: {
          $host: "quark.example.test:8443", $referring_domain: "$direct",
          $initial_host: "127.0.0.1:1421", $initial_referring_domain: "quark.example.test",
          $session_entry_host: "tauri.localhost:1421", $session_entry_referring_domain: "quark.example.test",
        },
      }, level);
      expect(e.properties.$host).toBe("self-hosted");
      expect(e.properties.$referring_domain).toBe("$direct");
      expect(e.properties.$initial_host).toBe("127.0.0.1:1421");
      expect(e.properties.$initial_referring_domain).toBe("self-hosted");
      expect(e.properties.$session_entry_host).toBe("tauri.localhost:1421");
      expect(e.properties.$session_entry_referring_domain).toBe("self-hosted");
    }
  });
  it("cleans an address inside text up to a space or quote, keeping the closing bracket", () => {
    const e = sanitizeEvent({
      properties: { note: "open https://h.example.test/a?x=(1)&connection=ZZ done" },
    }, "content");
    expect(e.properties.note).toBe("open https://self-hosted/a done");
    expect(JSON.stringify(e)).not.toContain("connection=");
    const stack = sanitizeEvent({
      properties: { $error_stack_trace: "at go (https://h.example.test/assets/index-Bx12Ab9Z.js:10:2)" },
    }, "content");
    expect(stack.properties.$error_stack_trace).toBe("at go (https://self-hosted/assets/index-Bx12Ab9Z.js:10:2)");
  });
  it("keeps an apostrophe inside an address, and the quotes around a quoted one", () => {
    const e = sanitizeEvent({ properties: { note: "failed: https://h/a?x=O'B&connection=ZZ done" } }, "content");
    expect(e.properties.note).toBe("failed: https://self-hosted/a done");
    expect(JSON.stringify(e)).not.toContain("connection=");
    const quoted = sanitizeEvent({ properties: { note: "'https://h/a?x=1'" } }, "content");
    expect(quoted.properties.note).toBe("'https://self-hosted/a'");
  });
  it("patterns each address when two or three are joined by a comma", () => {
    const two = sanitizeEvent({ properties: { note: "https://h.co/a,https://secret.corp/b" } }, "content");
    expect(two.properties.note).toBe("https://self-hosted/a,https://self-hosted/b");
    const around = sanitizeEvent({ properties: { note: "see https://h.co/a,https://secret.corp/b now" } }, "content");
    expect(around.properties.note).toBe("see https://self-hosted/a,https://self-hosted/b now");
    const three = sanitizeEvent({ properties: { note: "https://a.co/1,https://b.co/2,https://c.co/3" } }, "content");
    expect(three.properties.note).toBe("https://self-hosted/:id,https://self-hosted/:id,https://self-hosted/:id");
    const queryComma = sanitizeEvent({ properties: { note: "https://h.co/a?x=1,2&connection=ZZ done" } }, "content");
    expect(queryComma.properties.note).toBe("https://self-hosted/a done");
    expect(JSON.stringify(queryComma)).not.toContain("connection=");
  });
  it("returns a fixed word for an address that does not parse", () => {
    expect(urlPattern("https://[bad/x?connection=ZZ")).toBe("self-hosted");
    const e = sanitizeEvent({ properties: { $current_url: "https://[bad/x?connection=ZZ" } }, "content");
    expect(e.properties.$current_url).toBe("self-hosted");
  });
  it("patterns an upper-case scheme's address", () => {
    expect(urlPattern("HTTPS://EXAMPLE.TEST/v1/projects/prj_9?x=1")).toBe("https://self-hosted/v1/projects/:id");
  });
  it("replaces what follows /repos/, /memories/ and /memory/archive/, even a short word", () => {
    expect(apiPattern("/v1/projects/prj_1/repos/web")).toBe("/v1/projects/:id/repos/:id");
    expect(apiPattern("/v1/projects/prj_1/memories/notes")).toBe("/v1/projects/:id/memories/:id");
    expect(apiPattern("/v1/projects/prj_1/memories/web")).toBe("/v1/projects/:id/memories/:id");
    expect(apiPattern("/v1/memory/archive/2026-01")).toBe("/v1/memory/archive/:id");
    expect(apiPattern("/v1/projects/prj_1/tasks/tsk_2/messages?x=1")).toBe("/v1/projects/:id/tasks/:id/messages");
  });
  it("drops an exception's message at usage but keeps type and stack", () => {
    const event = {
      properties: {
        $exception_list: [{ type: "Error", value: "cannot open /Users/zzfake/notes.md and no task tsk_9 in project prj_9", stacktrace: { frames: [{ filename: "x.js", lineno: 3 }] } }],
        $exception_message: "cannot open /Users/zzfake/notes.md",
        $exception_values: ["cannot open /Users/zzfake/notes.md"],
        $exception_steps: [{ timestamp: "2026-01-01T00:00:00Z", text: "cannot open /Users/zzfake/notes.md" }],
        $exception_type: "Error",
      },
    };
    const usage = sanitizeEvent(JSON.parse(JSON.stringify(event)), "usage");
    const text = JSON.stringify(usage);
    expect(text).not.toContain("/Users/zzfake");
    expect(text).not.toContain("tsk_9");
    expect(usage.properties.$exception_list[0].type).toBe("Error");
    expect(usage.properties.$exception_list[0]).not.toHaveProperty("value");
    expect(usage.properties).not.toHaveProperty("$exception_message");
    expect(usage.properties).not.toHaveProperty("$exception_values");
    expect(JSON.stringify(usage.properties.$exception_steps)).not.toContain("/Users/zzfake");
    const content = sanitizeEvent(JSON.parse(JSON.stringify(event)), "content");
    expect(content.properties.$exception_message).toContain("/Users/zzfake/notes.md");
    expect(content.properties.$exception_list[0].value).toContain("tsk_9");
  });
});
