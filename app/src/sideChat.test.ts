import { describe, expect, it } from "vitest";
import type { SideChat, SideChatBrief, SideChatMessage } from "./api";
import { briefPill, briefTrail, chatsAbout, groupChats, markCites, matchesChat, parseBriefMessage, sideCommand, briefNote, briefToAttach, mentionAt, splitBriefs } from "./sideChat";

const chat = (id: string, over: Partial<SideChat> = {}): SideChat => ({
  id, project_id: "p1", title: id, anchor: null, state: "idle", archived: false,
  created_at: "2026-12-09T10:00:00Z", updated_at: "2026-12-09T10:00:00Z", ...over,
});

describe("cite marks", () => {
  it("marks [n] up to the number of sources, outside code", () => {
    const html = markCites("<p>Because [1] and [3]</p><pre><code>[1]</code></pre><p>[2]</p>", 2);
    expect(html).toContain('aria-label="Source 1">1</span> and [3]');
    expect(html).toContain("<code>[1]</code>");
    expect(html).toContain('aria-label="Source 2"');
    expect(markCites("<p>[1]</p>", 0)).toBe("<p>[1]</p>");
  });
});

describe("briefs", () => {
  const brief: SideChatBrief = {
    id: "b1", chat_id: "c1", project_id: "p1", intent: "do", ask: "Fix it", because: [], still_open: [], options: [], sources: [],
    state: "failed", update: false, error: "no session", sent_at: "2026-12-09T10:01:00Z", created_at: "2026-12-09T10:00:00Z",
  };
  const msg = (text: string, role: SideChatMessage["role"] = "status", brief_id: string | null = "b1"): SideChatMessage =>
    ({ id: text, chat_id: "c1", role, text, sources: [], follow_ups: [], suggestions: [], brief_id, created_at: "2026-12-09T10:02:00Z" });
  it("show their state in words", () => {
    expect(briefPill({ state: "queued" })).toEqual({ state: "queued", label: "Queued" });
    expect(briefPill({ state: "delivered" })).toEqual({ state: "done", label: "Delivered" });
  });
  it("trail their steps, the coordinator's questions and a failure", () => {
    const steps = briefTrail(brief, [msg("Queued for the coordinator's next turn"), msg("Which repo?", "coordinator"), msg("Other", "status", null)]);
    expect(steps.map((s) => s.state)).toEqual(["queued", "done", "failed"]);
    expect(steps[1].title).toBe("The coordinator asked: Which repo?");
    expect(steps[2].title).toBe("Not delivered: no session");
  });
  it("read back from the coordinator's message", () => {
    const b = parseBriefMessage(`Brief from side chat sc_01ab "Why "export" fails" about worker t1 (Export) [Do this]
Ask: Fix the Safari export button
Because:
- Safari drops the click
Still open:
- Firefox?
Sources:
- worker t1 (Export)
(Ask it for more with read_side_chat id sc_01ab; report what you do about it with side_chat_status.)`);
    expect(b).toEqual({ chatId: "sc_01ab", title: 'Why "export" fails', update: false, intent: "do", ask: "Fix the Safari export button", because: ["Safari drops the click"], stillOpen: ["Firefox?"] });
    expect(parseBriefMessage("Update from side chat sc_1 \"T\" [For context]\nAsk: x")?.update).toBe(true);
    expect(parseBriefMessage("Hello")).toBeNull();
  });
});

describe("finding side chats", () => {
  const all = {
    a: chat("a", { anchor: { kind: "worker", id: "t1" }, updated_at: "2026-12-09T11:00:00Z" }),
    b: chat("b", { anchor: { kind: "worker", id: "t1" }, updated_at: "2026-12-09T12:00:00Z" }),
    c: chat("c", { anchor: { kind: "decision", id: "d1" } }),
    d: chat("d", { archived: true, anchor: { kind: "worker", id: "t1" } }),
    e: chat("e", { last_line: "Pools pick by quota" }),
  };
  it("lists the ones about an object, newest first, without archived", () => {
    expect(chatsAbout(all, "p1", { kind: "worker", id: "t1" }).map((c) => c.id)).toEqual(["b", "a"]);
    expect(chatsAbout(all, "p1", { kind: "artifact", id: "plan" }, "t1")).toEqual([]);
  });
  it("groups them by what is open", () => {
    const g = groupChats(Object.values(all).filter((c) => !c.archived), [{ kind: "decision", id: "d1" }]);
    expect(g.open.map((c) => c.id)).toEqual(["c"]);
    expect(g.attached.map((c) => c.id)).toEqual(["b", "a"]);
    expect(g.standalone.map((c) => c.id)).toEqual(["e"]);
  });
  it("searches titles and last lines", () => {
    expect(matchesChat(all.e, "quota")).toBe(true);
    expect(matchesChat(all.e, "merge")).toBe(false);
  });
});

describe("/side", () => {
  it("starts a side chat from the main composer", () => {
    expect(sideCommand("/side why is CI red?")).toBe("why is CI red?");
    expect(sideCommand("/side")).toBe("");
    expect(sideCommand("/sidebar")).toBeNull();
    expect(sideCommand("start /side")).toBeNull();
  });
});

describe("briefs attached with @", () => {
  const brief = (id: string, ask: string) => `Brief from side chat ${id} "Is \\"FTS\\" enough?" about decision d1 (Search) [For context]\nAsk: ${ask}\nBecause:\n- Fine to 5M docs\n(Ask it for more with read_side_chat id ${id}; report what you do about it with side_chat_status.)`;
  it("splits a message from the briefs after it", () => {
    const text = `Start on search\n\n${brief("sc_1", "Use FTS")}\n\n${brief("sc_2", "Skip vectors")}`;
    const s = splitBriefs(text);
    expect(s.body).toBe("Start on search");
    expect(s.briefs.map((b) => [b.chatId, b.ask, b.because])).toEqual([["sc_1", "Use FTS", ["Fine to 5M docs"]], ["sc_2", "Skip vectors", ["Fine to 5M docs"]]]);
    expect(`${s.body}\n\n${s.tail}`).toBe(text);
    expect(splitBriefs(brief("sc_1", "x"))).toMatchObject({ body: "", briefs: [{ ask: "x" }] });
    expect(splitBriefs("See the Brief from side chat sc_1")).toEqual({ body: "See the Brief from side chat sc_1", briefs: [], tail: "" });
  });
  it("finds the @ word at the caret", () => {
    expect(mentionAt("as in @Is Po", 12)).toEqual({ start: 6, query: "Is Po" });
    expect(mentionAt("@", 1)).toEqual({ start: 0, query: "" });
    expect(mentionAt("mail me@example.com", 19)).toBeNull();
    expect(mentionAt("3 @ 4", 5)).toBeNull();
    expect(mentionAt("@Is Po\nnext", 11)).toBeNull();
  });
  it("attaches the latest brief unless the chat has answered since", () => {
    const answer = (at: string) => ({ role: "assistant", created_at: at }) as SideChatMessage;
    const b = (id: string, state: string, created_at: string, sent_at: string | null = null) => ({ id, state, created_at, sent_at }) as SideChatBrief;
    expect(briefToAttach({ messages: [answer("1")], briefs: [] })).toBeNull();
    expect(briefToAttach({ messages: [answer("1")], briefs: [b("a", "delivered", "2", "3")] })?.id).toBe("a");
    expect(briefToAttach({ messages: [answer("1"), answer("4")], briefs: [b("a", "delivered", "2", "3")] })).toBeNull();
    // Drafted before the last answer, sent after it: it says nothing of that answer.
    expect(briefToAttach({ messages: [answer("1"), answer("3")], briefs: [b("a", "delivered", "2", "4")] })).toBeNull();
    expect(briefToAttach({ messages: [answer("1")], briefs: [b("a", "delivered", "2", "3"), b("b", "draft", "4")] })?.id).toBe("b");
    expect(briefToAttach({ messages: [answer("1")], briefs: [b("a", "withdrawn", "2", "3")] })).toBeNull();
    expect(briefNote({ brief_sent_at: null }, () => "")).toContain("No brief yet");
    expect(briefNote({ brief_sent_at: "3", answers_since_brief: 1 }, () => "2m ago")).toBe("Brief sent 2m ago · 1 new answer, an update is drafted");
    expect(briefNote({ brief_sent_at: "3", answers_since_brief: 0 }, () => "2m ago")).toBe("Brief sent 2m ago · up to date");
  });
});
