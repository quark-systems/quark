// Where the console is pointed: one org, or the whole Quark Cloud Platform (instance admin). The
// mark tells the two apart at a glance (an org's initials on its tint, the platform's server glyph
// on solid ink), and the strip over every instance page says changes there cover every org.
import React from "react";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { initials } from "./text";

/** The scope's mark: an org's initials, or the Quark Cloud Platform's server tile. */
export function ScopeMark({ org, size = 26, className }: {
  /** The org's name; leave out for the Quark Cloud Platform. */
  org?: string;
  size?: number;
  className?: string;
}) {
  const style = { width: size, height: size };
  if (org === undefined) {
    return (
      <span aria-hidden="true" style={style} className={cx("grid flex-none place-items-center rounded-s bg-fg text-bg", className)}>
        <Icon name="server" size={Math.round(size * 0.55)} />
      </span>
    );
  }
  return (
    <span aria-hidden="true" style={style} className={cx("grid flex-none place-items-center rounded-s bg-accent-soft text-xs font-semibold text-fg", className)}>
      {initials(org)}
    </span>
  );
}

/** The line over every instance admin page: what you see and change here covers every org. */
export function ScopeStrip({ host, children, testid }: {
  /** This Quark Cloud's address, such as cloud.acme.dev. */
  host?: string;
  children?: React.ReactNode;
  testid?: string;
}) {
  return (
    <div role="note" data-testid={testid}
      className="flex min-h-9 flex-none flex-wrap items-center gap-x-2.5 gap-y-1 border-b border-line-2 bg-surface-2 px-7 py-1.5 font-sans text-s text-fg">
      <ScopeMark size={18} />
      <span className="min-w-0"><strong className="font-semibold">Instance admin.</strong>{" "}
        {children ?? <>What you see and change here covers every org{host ? <> on <span className="font-mono text-xs wrap-anywhere">{host}</span></> : null}.</>}
      </span>
    </div>
  );
}
