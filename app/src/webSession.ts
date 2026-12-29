// A browser page trades its cookie for a short token again and again. If the
// cookie now belongs to a different sign-in than the one this page loaded under,
// the page reloads and nothing from the last sign-in stays on screen.

export function webSessionChanged(previous: string | null, next: string | null): boolean {
  return Boolean(previous && next && previous !== next);
}

/** Reloads the page and never settles, so no caller acts on a token for another sign-in. */
export function reloadAndHang(): Promise<never> {
  if (typeof location !== "undefined") location.reload();
  return new Promise<never>(() => {});
}
