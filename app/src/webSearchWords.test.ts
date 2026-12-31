import { describe, expect, test } from "vitest";
import {
  dailyLimitProblem, keyProblemWords, keyStatusWords, keyValueProblem, lastProblemWords,
  missingSelectionWords, noKeyWhileOnWords, policyUrl, problemKindWords, removalConsequence,
  resetsWords, selectedProvider, stoppedWords, totalWords, unavailableWords, waitingWords,
  webSearchVisibility, workerHostsWords,
} from "./webSearchWords";
import type { WebSearchProvider, WebSearchState } from "./api/webSearch";

const provider = (over: Partial<WebSearchProvider> = {}): WebSearchProvider => ({
  id: "tavily", name: "Tavily", notice: "n", data_use: "d", policy_url: "https://example.test/",
  key: { saved: true, kept_in: "keychain" }, searches_today: 3, ...over,
});
const state = (over: Partial<WebSearchState> = {}): WebSearchState => ({
  available: true, unavailable_reason: null, can_change: true, enabled: false, provider: null,
  daily_limit: 500, searches_today: 12, resets_at: "2026-12-31T00:00:00Z", worker_hosts: "works",
  providers: [provider()], ...over,
});

describe("visibility", () => {
  test("hidden reasons hide; unavailable with any other reason is inert; available is full", () => {
    expect(webSearchVisibility({ available: false, unavailable_reason: "not_ready" })).toBe("hidden");
    expect(webSearchVisibility({ available: false, unavailable_reason: "not_in_quark_cloud" })).toBe("hidden");
    expect(webSearchVisibility({ available: false, unavailable_reason: "no_secret_store" })).toBe("inert");
    expect(webSearchVisibility({ available: false, unavailable_reason: "open_listener" })).toBe("inert");
    expect(webSearchVisibility({ available: false, unavailable_reason: null })).toBe("inert");
    expect(webSearchVisibility({ available: false, unavailable_reason: "mystery" })).toBe("inert");
    expect(webSearchVisibility({ available: true, unavailable_reason: null })).toBe("full");
  });
  test("inert reasons have their own sentence, unknown is general", () => {
    expect(unavailableWords("no_secret_store")).not.toBe(unavailableWords("open_listener"));
    expect(unavailableWords("mystery")).toContain("not available here");
  });
});

describe("keys", () => {
  test("status names where it is kept, never a value", () => {
    expect(keyStatusWords({ saved: true, kept_in: "keychain" })).toContain("Keychain");
    expect(keyStatusWords({ saved: true, kept_in: "managed" })).toContain("secret store");
    expect(keyStatusWords({ saved: true, kept_in: "weird" })).toBe("Key saved");
    expect(keyStatusWords({ saved: false })).toBe("No key saved");
  });
  test("problems are words, unknown problems are general", () => {
    expect(keyProblemWords("enter_again")).toContain("again");
    expect(keyProblemWords("store_failed")).toContain("stored");
    expect(keyProblemWords("weird")).toContain("Something went wrong");
  });
  test("a key is one line of visible ASCII, at most 512", () => {
    expect(keyValueProblem("not-a-real-key")).toBeNull();
    expect(keyValueProblem("")).toContain("first");
    expect(keyValueProblem("has space")).toContain("one line");
    expect(keyValueProblem("tab\there")).toContain("one line");
    expect(keyValueProblem("x".repeat(513))).toContain("too long");
  });
});

describe("stops and problems", () => {
  test("stopped reasons and every problem kind have words", () => {
    expect(stoppedWords("key_refused")).toContain("refused the key");
    expect(stoppedWords("quota_used_up", "Exa")).toBe("Stopped: the plan or credits at Exa are used up.");
    expect(problemKindWords("too_many_requests", "Tavily")).toBe("Tavily asked Quark to wait");
    expect(stoppedWords("weird")).toContain("Something went wrong");
    for (const k of ["key_refused", "quota_used_up", "too_many_requests", "request_refused", "provider_failed", "timed_out", "unreadable_answer"])
      expect(problemKindWords(k)).not.toBe("something went wrong");
    expect(problemKindWords("weird")).toBe("something went wrong");
  });
  test("last problem and waiting show their times", () => {
    expect(lastProblemWords({ kind: "timed_out", at: "2026-12-30T10:00:00Z" })).toContain("too long");
    expect(lastProblemWords(null)).toBeNull();
    expect(waitingWords("2026-12-30T11:00:00Z")).toContain("Waiting until");
    expect(waitingWords(null)).toBeNull();
    expect(resetsWords("2026-12-31T00:00:00Z")).toContain("starts anew");
    expect(workerHostsWords("off")).toContain("worker hosts");
    expect(workerHostsWords("works")).toBeNull();
  });
});

describe("selection and limits", () => {
  test("switching on needs a selected provider with a key", () => {
    expect(missingSelectionWords(state({ enabled: true, provider: null }))).toContain("No provider");
    expect(missingSelectionWords(state({ enabled: true, provider: "tavily", providers: [provider({ key: { saved: false } })] }))).toContain("No key saved");
    expect(missingSelectionWords(state({ enabled: true, provider: "tavily" }))).toBeNull();
    expect(missingSelectionWords(state({ enabled: false }))).toContain("No provider"); // Asked when turning on, not only while on.
    expect(noKeyWhileOnWords(provider({ name: "Exa", key: { saved: false } }))).toContain("Exa");
    expect(selectedProvider(state({ provider: "tavily" }))?.id).toBe("tavily");
    expect(totalWords(state())).toBe("12 of 500 searches today in all.");
  });
  test("daily limit is 1 to 10,000 whole", () => {
    expect(dailyLimitProblem(1)).toBeNull();
    expect(dailyLimitProblem(10000)).toBeNull();
    expect(dailyLimitProblem(0)).not.toBeNull();
    expect(dailyLimitProblem(10001)).not.toBeNull();
    expect(dailyLimitProblem(1.5)).not.toBeNull();
    expect(dailyLimitProblem("5")).not.toBeNull();
  });
  test("only web policy links open", () => {
    expect(policyUrl("https://example.test/p")).toBe("https://example.test/p");
    expect(policyUrl("javascript:alert(1)")).toBeNull();
    expect(policyUrl("")).toBeNull();
  });
  test("removing the selected provider says searches stop", () => {
    expect(removalConsequence(provider(), state({ provider: "tavily", enabled: true })).join(" ")).toContain("searches stop");
    expect(removalConsequence(provider(), state({ provider: "tavily" })).join(" ")).not.toContain("searches stop");
    expect(removalConsequence(provider({ id: "exa" }), state({ provider: "tavily", enabled: true })).join(" ")).not.toContain("searches stop");
  });
});
