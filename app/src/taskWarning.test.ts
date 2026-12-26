import { describe, expect, it } from "vitest";
import { taskWarning } from "./taskWarning";

describe("taskWarning", () => {
  it("titles a launch warning as a worker that may pause", () => {
    expect(taskWarning({ state: "running", warning: "IBM Bob will stop to ask before touching files outside the worktree" })).toEqual({
      title: "This worker may pause.",
      body: "IBM Bob will stop to ask before touching files outside the worktree",
    });
  });

  it("titles a retry warning as a worker that has not started", () => {
    expect(taskWarning({
      state: "running",
      warning: "Trying again: could not prepare the worker's harness: busy (try 2 of 5)",
      warning_kind: "retry",
    })).toEqual({
      title: "This worker has not started yet.",
      body: "Trying again: could not prepare the worker's harness: busy (try 2 of 5)",
    });
  });

  it("titles a warning with no kind as a launch warning", () => {
    expect(taskWarning({ warning: "may pause" })?.title).toBe("This worker may pause.");
  });

  it("shows nothing once the task is finished or failed", () => {
    for (const state of ["done", "failed", "cancelled"]) {
      expect(taskWarning({ state, warning: "Trying again: busy (try 5 of 5)", warning_kind: "retry" })).toBeNull();
    }
  });

  it("shows nothing while the task has no warning", () => {
    expect(taskWarning({ warning: null })).toBeNull();
    expect(taskWarning({ warning: undefined })).toBeNull();
    expect(taskWarning({ warning: "   " })).toBeNull();
  });
});
