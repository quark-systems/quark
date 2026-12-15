// Buttons. The `ui-btn` and kind classes stay on the element as hooks for the few places that
// size a button differently (the phone decision card); the look comes from the utilities.
import React from "react";
import { cx } from "./cx";
import { showFullTextWhenCut } from "./Fit";

export type ButtonKind = "primary" | "secondary" | "quiet" | "danger";

const KIND: Record<ButtonKind, string> = {
  primary: "border border-accent bg-accent text-on-tone font-semibold hover:not-disabled:bg-accent/90 disabled:bg-surface-3 disabled:border-line-2 disabled:text-faint disabled:font-medium",
  secondary: "border border-line-2 bg-surface-2 text-fg hover:not-disabled:bg-selection disabled:opacity-45",
  quiet: "border border-transparent bg-transparent text-dim hover:not-disabled:bg-selection hover:not-disabled:text-fg disabled:opacity-45",
  danger: "border border-red/40 bg-transparent text-danger-fg hover:not-disabled:bg-red/10 disabled:opacity-45",
};

/** The classes for a button of `kind`, for elements that are not a Button (a link, a Radix trigger). */
export function buttonClass(kind: ButtonKind = "secondary", extra?: string, iconOnly = false, wrap = false) {
  return cx(
    "ui-btn", kind,
    // Long text: a button never grows past its container (max-w-full); its label truncates, or wraps for `wrap`.
    "inline-flex max-w-full shrink-0 cursor-pointer items-center gap-1.5 rounded-m font-sans text-control no-underline transition-colors [&_svg]:shrink-0",
    // Padding and size are chosen here, not by an extra class, because two Tailwind padding classes on one element
    // resolve by stylesheet order: an icon-only button once kept px-3 and squeezed its 16px icon to a 4px sliver.
    iconOnly ? "size-[30px] justify-center p-0 whitespace-nowrap"
      : wrap ? "ui-btn-wrap min-h-control px-3 py-1.5 text-left whitespace-normal wrap-anywhere" : "h-control px-3 whitespace-nowrap",
    "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent disabled:cursor-default",
    KIND[kind], extra,
  );
}

/**
 * A button's label: text children go in a span that truncates (one line) or wraps (`wrap`), so a long
 * label ends in an ellipsis inside the button instead of running out of it.
 */
function label(children: React.ReactNode, wrap: boolean) {
  return React.Children.map(children, (c) => (typeof c === "string" || typeof c === "number"
    ? <span className={wrap ? "min-w-0" : "min-w-0 truncate"}>{c}</span> : c));
}

type Extra = { kind?: ButtonKind;
  /** The label wraps onto more lines instead of truncating: for answers people must read whole, like a decision's options. */
  wrap?: boolean };

/** A button in one of four weights: primary (one per view), secondary, quiet, or danger. */
export const Button = React.forwardRef<HTMLButtonElement, React.ButtonHTMLAttributes<HTMLButtonElement> & Extra>(
  function Button({ kind = "secondary", wrap = false, className, children, ...props }, ref) {
    return <button ref={ref} type="button" onMouseEnter={wrap ? undefined : showFullTextWhenCut} {...props} className={buttonClass(kind, className, false, wrap)}>{label(children, wrap)}</button>;
  });

/** A link styled as a Button, for actions that navigate (Cancel back to a list). */
export function ButtonLink({ kind = "secondary", wrap = false, className, children, ...props }: React.AnchorHTMLAttributes<HTMLAnchorElement> & Extra) {
  return <a onMouseEnter={wrap ? undefined : showFullTextWhenCut} {...props} className={buttonClass(kind, className, false, wrap)}>{label(children, wrap)}</a>;
}

/** An icon-only button, 30px square. `label` names it for screen readers and shows as its tooltip. */
export const IconButton = React.forwardRef<HTMLButtonElement, Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "aria-label"> & { label: string; kind?: ButtonKind }>(
  function IconButton({ label, kind = "quiet", className, children, ...props }, ref) {
    return (
      <button ref={ref} type="button" aria-label={label} title={props.title ?? label} {...props}
        className={buttonClass(kind, className, true)}>{children}</button>
    );
  });
