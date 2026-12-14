// Console: Settings. The org's own rules: how people sign in, and how long a session lasts. Tools
// (agents, GitHub, issue trackers, clouds) have a page of their own.
import React from "react";
import type { CloudOrg } from "./api";

export function Section({ title, sub, children }: { title: string; sub: string; children: React.ReactNode }) {
  return (
    <section className="c-card" aria-label={title} style={{ maxWidth: 820 }}>
      <div><h2 className="heading">{title}</h2><p className="small ink-3">{sub}</p></div>
      {children}
    </section>
  );
}

export function Settings({ org, tools }: { org: CloudOrg; tools: { href: string; onClick: (e: React.MouseEvent) => void } }) {
  return (
    <>
      <header className="c-head"><h1 className="title">Settings</h1><span className="ink-3">{org.name}</span></header>
      <p className="ink-3" style={{ maxWidth: 820 }}>Agents, GitHub and the org's other tools are on <a {...tools}>Tools</a>.</p>
      <Section title="Sign-in" sub="How people sign in and how long a session lasts.">
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Identity provider</span><span className="ink-2">GitHub</span></div>
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Session</span><span className="ink-2">30 days unused; access changes reach every Cluster within 15 minutes</span></div>
        <span className="small ink-3">w3id sign-in, with groups that set roles, comes later.</span>
      </Section>
    </>
  );
}
