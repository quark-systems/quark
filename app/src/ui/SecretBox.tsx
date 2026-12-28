// A value that must not be recorded: a secret shown once, a one-time link or a sign-in code.
// The `ph-no-capture` class is the mark posthog-js honours for both click capture and session
// replay: nothing inside it (text, attributes, or a click on it or inside it) is sent. Wrap the
// whole thing that shows the value — QR code and address included — so a neighbour click cannot
// pick it up either. Put no value in `title` or `aria-label` inside: those are attributes too.
import React from "react";

export function SecretBox({ children, testid, className }: {
  children: React.ReactNode;
  testid?: string;
  className?: string;
}) {
  return <div className={["ph-no-capture", className].filter(Boolean).join(" ")} data-testid={testid} ph-no-capture="">{children}</div>;
}
