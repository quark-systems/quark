// An address the app has no page for: say so, and offer the way back to
// All projects. Navigation stays in the hash, so a Quark served under a
// path prefix keeps its prefix.
import React from "react";
import { go } from "../nav";
import { Button, EmptyState } from "../ui";

export function NotFound() {
  return (
    <>
      <div className="header"><h1>Not found</h1></div>
      <div className="screen scroll">
        <EmptyState
          title="This page doesn't exist"
          testid="not-found"
          action={<Button kind="primary" onClick={() => go({ name: "projects" })} data-testid="not-found-back">Back to All projects</Button>}
        >
          The address you opened has no page in Quark. Go back to All projects, or pick a project from the left list.
        </EmptyState>
      </div>
    </>
  );
}
