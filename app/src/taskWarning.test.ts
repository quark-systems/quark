import { describe, expect, it } from "vitest";
import { taskWarning } from "./taskWarning";

describe("taskWarning", () => {
  it("shows a launch warning in bold fact plus reason", () => {
    expect(taskWarning({ warning: "IBM Bob will stop to ask before touching files outside the worktree" })).toEqual({
      title: "This worker may pause.",
      body: "IBM Bob will stop to ask before touching files outside the worktree",
    });
  });

  it("shows a retry warning as it is", () => {
    expect(taskWarning({ warning: "Trying again: could not prepare the worker's harness: busy (try 2 of 5)" })?.body)
      .toContain("try 2 of 5");
  });

  it("shows nothing while the task has no warning", () => {
    expect(taskWarning({ warning: null })).toBeNull();
    expect(taskWarning({ warning: undefined })).toBeNull();
    expect(taskWarning({ warning: "   " })).toBeNull();
  });
});
