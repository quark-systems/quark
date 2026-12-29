import { createRequire } from "node:module";
import { describe, expect, it } from "vitest";
import { analyticsConfig, apiPattern, sanitizeEvent, urlPattern } from "./analytics";

// posthog-js's own chain builder, from the transitive @posthog/browser-common
// package, so chain tests use the real format rather than a hand-written one.
const { getElementsChainString } = createRequire(import.meta.url)(
  "../node_modules/@posthog/browser-common/dist/utils/autocapture-utils.js",
) as { getElementsChainString: (elements: Record<string, any>[]) => string };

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
  it("keeps only allowlisted attributes on $elements, and rebuilds the chain from them", () => {
    const element = {
      tag_name: "button", $el_text: "Open", nth_child: 1, nth_of_type: 1, classes: ["btn", "prj_9"],
      attr__type: "button", attr__role: "button", attr__id: "zz-id", attr__name: "zz-name",
      attr__href: "https://example.test/pair/zz", attr__value: "zz-value", attr__class: "btn prj_9",
      "attr__aria-label": "Open prj_9", "attr__aria-expanded": "true", "attr__aria-valuetext": "prj_9",
      "attr__aria-controls": "zz-panel", "attr__data-testid": "updates-row-prj_9", "attr__data-value": "zz",
    };
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({ event: "$autocapture", properties: { $elements: [element], $elements_chain: `button:attr__id="zz-id"`, $el_text: "Open" } }, level);
      const el = e.properties.$elements[0];
      expect(el).toEqual({ tag_name: "button", ...(level === "content" ? { $el_text: "Open" } : {}), attr__type: "button", attr__role: "button", "attr__aria-expanded": "true", nth_child: 1, nth_of_type: 1 });
      expect(e.properties.$elements_chain).toBe(level === "content"
        ? 'button:attr__aria-expanded="true"attr__role="button"attr__type="button"nth-child="1"nth-of-type="1"text="Open"'
        : 'button:attr__aria-expanded="true"attr__role="button"attr__type="button"nth-child="1"nth-of-type="1"');
      if (level === "usage") expect(e.properties).not.toHaveProperty("$el_text");
      expect(JSON.stringify(e)).not.toContain("data-testid");
      expect(JSON.stringify(e)).not.toContain("updates-row");
      expect(JSON.stringify(e)).not.toContain("zz-id");
      expect(JSON.stringify(e)).not.toContain("prj_9");
    }
  });
  it("drops selectors, external click urls and promoted data-ph-capture attributes, keeping token and distinct_id", () => {
    const e = sanitizeEvent({
      event: "$dead_click",
      properties: {
        $event_type: "click", $ce_version: 1,
        $elements: [{ tag_name: "button", attr__type: "button", "attr__aria-hidden": "true", "attr__aria-hidden2": "x" }],
        $elements_chain: 'button:attr__id="zz"',
        $element_selectors: ["#zz-id button"], $external_click_url: "https://example.test/pair/zz",
        "promoted-secret": "zz-value", surface: "app", telemetry_level: "usage",
        token: "phc_test_key", distinct_id: "install-1",
      },
    }, "content");
    expect(e.properties).not.toHaveProperty("$element_selectors");
    expect(e.properties).not.toHaveProperty("$external_click_url");
    expect(e.properties).not.toHaveProperty("promoted-secret");
    expect(e.properties.token).toBe("phc_test_key");
    expect(e.properties.distinct_id).toBe("install-1");
    expect(e.properties.surface).toBe("app");
    expect(e.properties.$elements_chain).toBe('button:attr__aria-hidden="true"attr__type="button"nth-child="0"nth-of-type="0"');
  });
  it("reads a chain-only event, as posthog-js builds it, and rebuilds it reduced", () => {
    // As getElementsChainString writes it: pairs sorted, attr__id and attr_id
    // both present, classes after the tag, text from $el_text.
    const chain = 'button:attr__data-testid="updates-row-prj_9"attr__id="zz-id"attr__type="button"attr_id="zz-id"nth-child="1"nth-of-type="1"text="Open";div.zz-id-class:attr__id="zz-ancestor"attr_id="zz-ancestor"nth-child="3"nth-of-type="2"';
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({ properties: { $elements_chain: chain, $el_text: "Open", token: "phc_test_key", distinct_id: "install-1" } }, level);
      expect(e.properties.$elements_chain).toBe(level === "content"
        ? 'button:attr__type="button"nth-child="1"nth-of-type="1"text="Open";div:nth-child="3"nth-of-type="2"'
        : 'button:attr__type="button"nth-child="1"nth-of-type="1";div:nth-child="3"nth-of-type="2"');
      expect(JSON.stringify(e)).not.toContain("zz-id");
      expect(JSON.stringify(e)).not.toContain("prj_9");
      if (level === "usage") expect(e.properties).not.toHaveProperty("$el_text");
      expect(e.properties.token).toBe("phc_test_key");
    }
  });
  it("reads chain values with quotes, backslashes, semicolons and line breaks", () => {
    const chain = 'button:attr__type="button"attr__data-unlisted="a=\\"b; c\\\\d"aria-label="say \\"hi\\"; now"nth-child="1"nth-of-type="1"text="line1\nline2"';
    const e = sanitizeEvent({ properties: { $elements_chain: chain } }, "content");
    expect(e.properties.$elements_chain).toBe('button:attr__type="button"nth-child="1"nth-of-type="1"text="line1\nline2"');
    expect(JSON.stringify(e)).not.toContain("say");
    expect(JSON.stringify(e)).not.toContain("data-unlisted");
  });
  it("sends only known type, role, autocomplete and rel values, and no lang", () => {
    const cases: { name: string; known: string; tag: string }[] = [
      { name: "type", known: "button", tag: "button" },
      { name: "role", known: "button", tag: "div" },
      { name: "autocomplete", known: "email", tag: "input" },
      { name: "rel", known: "noopener noreferrer", tag: "a" },
    ];
    for (const { name, known, tag } of cases) {
      for (const value of ["old-prototype", known]) {
        const el: Record<string, any> = { tag_name: tag, nth_child: 1, nth_of_type: 1, [`attr__${name}`]: value };
        const fromElements = sanitizeEvent({ properties: { $elements: [el] } }, "usage");
        const fromChain = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([el]) } }, "usage");
        if (value === known) {
          expect(fromElements.properties.$elements[0]).toHaveProperty(`attr__${name}`, value);
          expect(fromChain.properties.$elements_chain).toContain(`attr__${name}="${value}"`);
        } else {
          expect(fromElements.properties.$elements[0]).not.toHaveProperty(`attr__${name}`);
          expect(fromChain.properties.$elements_chain).not.toContain(`attr__${name}`);
        }
      }
    }
    // A `section-*` autocomplete token is not a listed word either, even
    // beside a listed one.
    for (const value of ["section-old-prototype", "section-prj_9 email"]) {
      const el: Record<string, any> = { tag_name: "input", nth_child: 1, nth_of_type: 1, attr__autocomplete: value };
      expect(sanitizeEvent({ properties: { $elements: [el] } }, "usage").properties.$elements[0]).not.toHaveProperty("attr__autocomplete");
      expect(sanitizeEvent({ properties: { $elements_chain: getElementsChainString([el]) } }, "usage").properties.$elements_chain).not.toContain("attr__autocomplete");
    }
    // A `lang` value is never sent, whatever it is.
    const el = { tag_name: "div", nth_child: 1, nth_of_type: 1, attr__lang: "en" };
    expect(sanitizeEvent({ properties: { $elements: [el] } }, "usage").properties.$elements[0]).not.toHaveProperty("attr__lang");
    expect(sanitizeEvent({ properties: { $elements_chain: getElementsChainString([el]) } }, "usage").properties.$elements_chain).not.toContain("attr__lang");
  });
  it("sends an unparseable chain as empty", () => {
    for (const bad of ['button:attr__id="unclosed', "button no-colon", 'button:attr__type=button', 'button:attr__type="button"trailing', "button:"]) {
      const e = sanitizeEvent({ properties: { $elements_chain: bad } }, "usage");
      expect(e.properties.$elements_chain).toBe("");
    }
  });
  // Chains built by posthog-js's own getElementsChainString
  // (@posthog/browser-common 0.16.15, shipped with posthog-js 1.467.3), not
  // by hand, so the parser is checked against the real format.
  it("round-trips an element with only allowed attributes exactly as posthog-js writes it", () => {
    const el = { tag_name: "button", nth_child: 1, nth_of_type: 1, attr__type: "button", attr__role: "button", "attr__aria-expanded": "true" };
    const chain = getElementsChainString([el]);
    expect(chain).toBe('button:attr__aria-expanded="true"attr__role="button"attr__type="button"nth-child="1"nth-of-type="1"');
    const e = sanitizeEvent({ properties: { $elements_chain: chain } }, "usage");
    expect(e.properties.$elements_chain).toBe(chain);
  });
  it("reads real chains with quotes, backslashes, semicolons, line breaks and addresses", () => {
    // Text survives at content, in posthog-js's escaping; hidden values do not.
    const preserved: { el: Record<string, any>; want: string }[] = [
      { el: { tag_name: "button", $el_text: 'say "hi"', nth_child: 1, nth_of_type: 1, attr__type: "button" }, want: 'text="say \\"hi\\""' },
      { el: { tag_name: "button", $el_text: "c\\d", nth_child: 1, nth_of_type: 1, attr__type: "button" }, want: 'text="c\\d"' },
      { el: { tag_name: "button", $el_text: "a;b\nc", nth_child: 1, nth_of_type: 1, attr__type: "button" }, want: 'text="a;b\nc"' },
      { el: { tag_name: "button", $el_text: "open https://example.test/v1/projects/prj_9", nth_child: 1, nth_of_type: 1, attr__type: "button" }, want: 'text="open https://self-hosted/v1/projects/:id"' },
    ];
    for (const { el, want } of preserved) {
      const e = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([el]) } }, "content");
      expect(e.properties.$elements_chain).toContain(want);
      expect(e.properties.$elements_chain).toContain('attr__type="button"');
    }
    // An address in the text is patterned before the chain is read.
    const addressed = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([{ tag_name: "button", $el_text: "open https://example.test/v1/projects/prj_9", nth_child: 1, nth_of_type: 1, attr__type: "button" }]) } }, "content");
    expect(JSON.stringify(addressed)).not.toContain("prj_9");
    // A title built to look like a pair is dropped with the attribute.
    const titled = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([{ tag_name: "button", nth_child: 1, nth_of_type: 1, attr__type: "button", attr__title: 'x"type="HIDDEN"' }]) } }, "content");
    expect(JSON.stringify(titled)).not.toContain("HIDDEN");
    // A class with a colon is not a chain posthog-js's grammar can hold: the
    // head and the pairs cannot be told apart, so the chain is sent as "".
    const colonClass = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([{ tag_name: "button", nth_child: 1, nth_of_type: 1, attr__class: "zz:colon", attr__type: "button" }]) } }, "usage");
    expect(colonClass.properties.$elements_chain).toBe("");
    // A value ending in a backslash is ambiguous in posthog-js's format (it
    // reads as an escaped quote), so the chain does not parse and is "".
    const trailing = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([{ tag_name: "button", $el_text: "path\\", nth_child: 1, nth_of_type: 1, attr__type: "button" }]) } }, "content");
    expect(trailing.properties.$elements_chain).toBe("");
  });
  it("scrubs selector fields from web vitals, keeping the numbers", () => {
    const e = sanitizeEvent({
      properties: {
        $web_vitals_LCP_event: { name: "LCP", value: 123, navigationId: "nav-1", attribution: { target: "#zz-id", largestShiftTarget: "#zz-id", largestShiftValue: 0.1, url: "https://example.test/v1/projects/prj_9" } },
        $web_vitals_LCP_value: 123,
      },
    }, "usage");
    expect(e.properties.$web_vitals_LCP_event).toEqual({ name: "LCP", value: 123, navigationId: "nav-1", attribution: { largestShiftValue: 0.1, url: "https://self-hosted/v1/projects/:id" } });
    expect(JSON.stringify(e)).not.toContain("zz-id");
  });
  it("leaves heatmap data with a patterned key and coordinates only", () => {
    const e = sanitizeEvent({ event: "$$heatmap", properties: { $heatmap_data: { "https://example.test/v1/projects/prj_9?x=1": [{ x: 1, y: 2, type: "click" }] } } }, "usage");
    expect(e.properties.$heatmap_data).toEqual({ "https://self-hosted/v1/projects/:id": [{ x: 1, y: 2, type: "click" }] });
  });
  it("keeps survey questions and responses with addresses cleaned, at both levels", () => {
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({
        event: "survey sent",
        properties: {
          $survey_id: "survey-1", $survey_questions: [{ id: "q1", question: "See https://example.test/v1/projects/prj_9", response: "yes" }],
          $survey_response: "answered https://example.test/v1/projects/prj_9",
        },
      }, level);
      expect(JSON.stringify(e)).not.toContain("prj_9");
      expect(e.properties.$survey_response).toBe("answered https://self-hosted/v1/projects/:id");
    }
  });
  it("sends no element text from the console, at either level", () => {
    const el = { tag_name: "button", $el_text: "Ada Lovelace", nth_child: 1, nth_of_type: 1, attr__type: "button", attr__role: "button" };
    for (const level of ["usage", "content"] as const) {
      const e = sanitizeEvent({ properties: { $elements: [el], $el_text: "Ada Lovelace", token: "k", distinct_id: "d" } }, level, "console");
      expect(JSON.stringify(e)).not.toContain("Ada Lovelace");
      expect(e.properties.$elements[0]).toMatchObject({ tag_name: "button", attr__type: "button", attr__role: "button" });
      expect((e.properties as any).$elements_chain).not.toContain("text=");
      const chainOnly = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([el]) } }, level, "console");
      expect(JSON.stringify(chainOnly)).not.toContain("Ada Lovelace");
      expect(analyticsConfig(level, "console").mask_all_text).toBe(true);
    }
    // The app at content still sends ordinary element text.
    const app = sanitizeEvent({ properties: { $elements: [el] } }, "content", "app");
    expect(app.properties.$elements[0].$el_text).toBe("Ada Lovelace");
    expect(analyticsConfig("content", "app").mask_all_text).toBe(false);
  });
  it("drops element text for a click on marked person text, keeping the click", () => {
    const marked = { tag_name: "span", $el_text: "Ada Lovelace", nth_child: 1, nth_of_type: 1, "attr__data-person-text": "1" };
    const around = { tag_name: "div", $el_text: "Accountable: Ada Lovelace", nth_child: 1, nth_of_type: 1 };
    const e = sanitizeEvent({ properties: { $elements: [marked, around], $el_text: "Ada Lovelace", token: "k", distinct_id: "d" } }, "content");
    expect(JSON.stringify(e)).not.toContain("Ada Lovelace");
    expect(e.properties.$elements).toHaveLength(2);
    expect(e.properties.$elements[0]).not.toHaveProperty("attr__data-person-text");
    expect((e.properties as any).$elements_chain).not.toContain("text=");
    const chainOnly = sanitizeEvent({ properties: { $elements_chain: getElementsChainString([marked, around]) } }, "content");
    expect(JSON.stringify(chainOnly)).not.toContain("Ada Lovelace");
    expect(chainOnly.properties.$elements_chain).toContain("span:");
    // An unmarked click at content keeps its text.
    const plain = sanitizeEvent({ properties: { $elements: [{ tag_name: "button", $el_text: "Save", nth_child: 1, nth_of_type: 1, attr__type: "button" }] } }, "content");
    expect(plain.properties.$elements[0].$el_text).toBe("Save");
  });
  it("sends no $el_text when the chain cannot be read, or no elements were read", () => {
    // A value ending in a backslash does not parse: nobody knows whether the
    // element was marked, so the chain and the text both go.
    const unreadable = sanitizeEvent({ properties: { $elements_chain: 'button:attr__type="button"nth-child="1"nth-of-type="1"text="path\\"', $el_text: "Ada Lovelace" } }, "content");
    expect(unreadable.properties.$elements_chain).toBe("");
    expect(unreadable.properties).not.toHaveProperty("$el_text");
    const noElements = sanitizeEvent({ properties: { $el_text: "Ada Lovelace" } }, "content");
    expect(noElements.properties).not.toHaveProperty("$el_text");
    // A chain that reads, unmarked, still sends its text.
    const read = sanitizeEvent({ properties: { $elements_chain: 'button:attr__type="button"nth-child="1"nth-of-type="1"text="Save"', $el_text: "Save" } }, "content");
    expect(read.properties.$el_text).toBe("Save");
  });
  it("holds element attributes back where posthog-js builds elements, at both levels", () => {
    for (const level of ["usage", "content"] as const) {
      const config = analyticsConfig(level);
      expect(config.autocapture.element_attribute_ignorelist).toContain("id");
      expect(config.autocapture.element_attribute_ignorelist).toContain("data-testid");
      expect(config.capture_dead_clicks.element_attribute_ignorelist).toContain("href");
      expect(config.capture_performance).toEqual({ web_vitals: true, web_vitals_attribution: false });
    }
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
