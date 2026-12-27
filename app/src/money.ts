// Amounts of money and tokens, short enough for a table cell or a tile.

/** US dollars: cents under $100, whole dollars above. */
export function usd(n?: number | null): string {
  if (n == null) return "–";
  if (n > 0 && n < 0.01) return "<$0.01";
  return n < 100 ? `$${n.toFixed(2)}` : `$${Math.round(n).toLocaleString("en-US")}`;
}

export function tokens(n?: number | null): string {
  if (n == null) return "–";
  if (n < 1000) return String(Math.round(n));
  if (n < 1_000_000) return `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}
