import { describe, expect, it } from "vitest";
import { taskWarnings } from "./taskWarning";

describe("taskWarnings", () => {
  it("titles a launch warning as a worker that may pause", () => {
    expect(taskWarnings({ state: "running", warnings: [{ reason: "IBM Bob will stop to ask before touching files outside the worktree" }] })).toEqual([
      { title: "This worker may pause.", body: "IBM Bob will stop to ask before touching files outside the worktree" },
    ]);
  });

  it("titles a retry warning as a worker that has not started", () => {
    expect(taskWarnings({
      state: "running",
      warnings: [{ reason: "Trying again: could not prepare the worker's harness: busy (try 2 of 5)", kind: "retry" }],
    })).toEqual([
      { title: "This worker has not started yet.", body: "Trying again: could not prepare the worker's harness: busy (try 2 of 5)" },
    ]);
  });

  it("titles an opencode_config warning by its kind, not its text", () => {
    expect(taskWarnings({
      state: "running",
      warnings: [{ reason: "This worker may pause.", kind: "opencode_config" }],
    })).toEqual([{ title: "This worker can't use Quark's tools.", body: "This worker may pause." }]);
  });

  it("titles a warning with no kind as a launch warning", () => {
    expect(taskWarnings({ warnings: [{ reason: "may pause" }] })[0].title).toBe("This worker may pause.");
  });

  it("shows every warning a launch carries, each with its own title", () => {
    expect(taskWarnings({
      state: "running",
      warnings: [
        { reason: "OPENCODE_CONFIG_CONTENT and OPENCODE_CONFIG are both set", kind: "opencode_config" },
        { reason: "IBM Bob will stop to ask", kind: "launch" },
      ],
    })).toEqual([
      { title: "This worker can't use Quark's tools.", body: "OPENCODE_CONFIG_CONTENT and OPENCODE_CONFIG are both set" },
      { title: "This worker may pause.", body: "IBM Bob will stop to ask" },
    ]);
  });

  it("shows nothing once the task is finished or failed", () => {
    for (const state of ["done", "failed", "cancelled"]) {
      expect(taskWarnings({ state, warnings: [{ reason: "Trying again: busy (try 5 of 5)", kind: "retry" }] })).toEqual([]);
    }
  });

  it("shows nothing while the task has no warnings", () => {
    expect(taskWarnings({ warnings: null })).toEqual([]);
    expect(taskWarnings({ warnings: undefined })).toEqual([]);
    expect(taskWarnings({ warnings: [{ reason: "   " }] })).toEqual([]);
  });
});
