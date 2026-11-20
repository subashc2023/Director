/**
 * Whether a composer chip's `label` is longer than what a cut-short chip still shows (six
 * characters and the ellipsis: app.css's 7ch floor), so it may be cut. A shorter one never is.
 */
export function cuttable(label: string): boolean {
  return Array.from(label).length > 7;
}

/** "812", "94.8k", "272k", "1M": a token count, a context meter's or a model's context length. */
export function compactTokens(count: number): string {
  if (count >= 1_000_000) return `${Number((count / 1_000_000).toFixed(2))}M`;
  if (count >= 1000) return `${Number((count / 1000).toFixed(1))}k`;
  return String(count);
}

const LEDGER_UNITS = [
  [1_000, "k", 2],
  [1_000_000, "M", 3],
  [1_000_000_000, "B", 3],
] as const;

/**
 * "950", "12.35k", "2.432M", "1.235B": a ledger's token count, with its decimals fixed so a
 * column's figures line up (`compactTokens` drops them, for a figure on its own). A count that
 * rounds up to 1,000 of a unit takes the next one.
 */
export function ledgerTokens(count: number): string {
  if (count < 1000) return String(count);
  let text = "";
  for (const [size, unit, digits] of LEDGER_UNITS) {
    const scaled = (count / size).toFixed(digits);
    text = `${scaled}${unit}`;
    if (Number(scaled) < 1000) break;
  }
  return text;
}

/**
 * "Warns from 64k, every 12.8k · Compacts at 96k": when a chat is warned that its context is
 * filling up (`warnAt`, lowest first, as `SessionContext::warn_at_tokens`) and when it compacts.
 */
export function compactionLabel(warnAt: readonly number[], compactAt: number): string {
  const compacts = `Compacts at ${compactTokens(compactAt)}`;
  const [first, second] = warnAt;
  if (first === undefined) return compacts;
  const warns =
    second === undefined
      ? `Warns at ${compactTokens(first)}`
      : `Warns from ${compactTokens(first)}, every ${compactTokens(second - first)}`;
  return `${warns} · ${compacts}`;
}

/** The date and time on this device's clock, or "–" for none. */
export function formatDateTime(iso: string | null): string {
  return iso === null ? "–" : new Date(iso).toLocaleString();
}

/** "<1 ms", "15 ms", "1.4 s", "2 min 5 s": how long something ran, from whole milliseconds. */
export function formatDuration(ms: number): string {
  if (ms < 1) return "<1 ms";
  if (ms < 1000) return `${ms} ms`;
  // Rounded first, so 59.96 s shows as 1 min 0 s, not 60 s.
  const tenths = Math.round(ms / 100);
  if (tenths < 600) return `${tenths / 10} s`;
  const seconds = Math.round(ms / 1000);
  return `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
}

/**
 * "14:05", or "tomorrow 09:00" when it falls on a later day: a time within the next day (a chat's
 * timer), on this device's clock.
 */
export function clockTime(iso: string, now: Date = new Date()): string {
  const at = new Date(iso);
  const time = at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return at > now && at.toDateString() !== now.toDateString() ? `tomorrow ${time}` : time;
}

const units: [limit: number, unit: Intl.RelativeTimeFormatUnit, seconds: number][] = [
  [60, "second", 1],
  [3600, "minute", 60],
  [86_400, "hour", 3600],
  [604_800, "day", 86_400],
];
const relative = new Intl.RelativeTimeFormat("en", { numeric: "auto", style: "short" });

/** "3 min. ago", "yesterday", or the date once it is over a week old. */
export function timeAgo(iso: string, now: number = Date.now()): string {
  const seconds = Math.round((now - new Date(iso).getTime()) / 1000);
  if (seconds < 5) return "just now";
  for (const [limit, unit, size] of units) {
    if (seconds < limit) return relative.format(-Math.floor(seconds / size), unit);
  }
  return new Date(iso).toLocaleDateString();
}
