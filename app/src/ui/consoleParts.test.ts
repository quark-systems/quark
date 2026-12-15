import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { AgentRow, Banner, EmptyState, RolePicker, SetupList, StatTile } from ".";

const html = (el: React.ReactElement) => renderToStaticMarkup(el);
const h = React.createElement;

describe("Banner", () => {
  it("announces danger at once and the rest politely", () => {
    expect(html(h(Banner, { tone: "danger", title: "Can't wake." }))).toContain('role="alert"');
    expect(html(h(Banner, { tone: "ok", title: "Connected." }))).toContain('role="status"');
  });
});

describe("AgentRow", () => {
  const methods = [{ id: "subscription", label: "Subscription", checked: true }, { id: "api_key", label: "API key", checked: false, unavailable: "Not on Quark Cloud yet" }];
  it("names the agent from its id and keeps the last sign-in method checked", () => {
    const out = html(h(AgentRow, { mode: "admin", harness: "claude-code", status: "Anthropic", on: true, onToggle: () => {}, methods }));
    expect(out).toContain("Claude Code");
    expect(out).toContain("Keep at least one way to sign in.");
    expect(out).toContain("Not on Quark Cloud yet");
    expect(out).toContain(">On<");
  });
  it("hides the methods while the agent is off", () => {
    const out = html(h(AgentRow, { mode: "admin", harness: "bob", status: "IBM", on: false, onToggle: () => {}, methods }));
    expect(out).not.toContain("Subscription");
    expect(out).toContain(">Off<");
  });
  it("offers the one next step for a person", () => {
    const row = (state: "none" | "connected" | "broken") => html(h(AgentRow, { mode: "person", harness: "kiro", status: "", state, onConnect: () => {}, onDisconnect: () => {} }));
    expect(row("none")).toContain(">Connect<");
    expect(row("connected")).toContain("Disconnect");
    expect(row("connected")).toContain("Connected");
    expect(row("broken")).toContain("Reconnect");
    expect(row("broken")).toContain("Needs you");
  });
  it("gives an agent that is not offered no control", () => {
    const out = html(h(AgentRow, { mode: "coming", harness: "codex", status: "OpenAI" }));
    expect(out).toContain("Coming");
    expect(out).not.toContain("<button");
  });
});

describe("SetupList", () => {
  it("counts progress and marks the current step", () => {
    const out = html(h(SetupList, { steps: [
      { id: "a", title: "Create your org", state: "done", href: "/console/settings" },
      { id: "b", title: "Connect GitHub", state: "current" },
      { id: "c", title: "Allow agents", state: "todo" },
    ] }));
    expect(out).toContain("1 of 3 done");
    expect(out).toContain('aria-current="step"');
    expect(out).toContain('href="/console/settings"');
  });
});

describe("RolePicker", () => {
  it("offers Owner only to owners", () => {
    expect(html(h(RolePicker, { value: "member", onChange: () => {} }))).not.toContain("Owner");
    expect(html(h(RolePicker, { value: "member", onChange: () => {}, canGrantOwner: true }))).toContain("Owner");
  });
});

describe("EmptyState and StatTile", () => {
  it("render their words", () => {
    expect(html(h(EmptyState, { title: "No projects yet" }))).toContain("No projects yet");
    expect(html(h(StatTile, { label: "Runtime hours", value: "412 h" }))).toContain("412 h");
  });
});
