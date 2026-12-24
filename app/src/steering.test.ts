import { describe, expect, it } from "vitest";
import type { TaskMessage } from "./api";
import { onItsWay, reached, sent, trailOf, waiting } from "./steering";

const now = Date.parse("2026-12-24T12:00:00Z");
const m = (over: Partial<TaskMessage>): TaskMessage => ({ id: "m", text: "Use the new parser", status: "queued", sent_at: "2026-12-24T11:59:00Z", ...over } as TaskMessage);

describe("messages to a worker", () => {
  it("separates those waiting from those it got", () => {
    const list = [m({ id: "a", status: "answered" }), m({ id: "b" })];
    expect(waiting(list).map((x) => x.id)).toEqual(["b"]);
    expect(sent(list).map((x) => x.id)).toEqual(["a"]);
  });

  it("follows a waiting message for as long as it waits, a sent one for half an hour, an answered one not at all", () => {
    const old = "2026-12-24T11:00:00Z";
    expect(onItsWay([m({ sent_at: old })], now)).toBe(true);
    expect(onItsWay([m({ status: "delivered" })], now)).toBe(true);
    expect(onItsWay([m({ status: "delivered", sent_at: old })], now)).toBe(false);
    expect(onItsWay([m({ status: "answered" })], now)).toBe(false);
  });

  it("says how far a message came, and what is still to happen", () => {
    const read = m({ status: "read", delivered_at: "2026-12-24T11:59:10Z", read_at: "2026-12-24T11:59:20Z" });
    expect(reached(read)).toEqual({ word: "Read", at: read.read_at });
    expect(trailOf(read).map((s) => [s.state, s.title])).toEqual([["done", "Sent"], ["done", "Read"], ["busy", "Working on it"]]);
    const answered = m({ ...read, status: "answered", answered_at: "2026-12-24T11:59:50Z" });
    expect(trailOf(answered).map((s) => s.title)).toEqual(["Sent", "Read", "Answered"]);
  });
});
