import type { Use } from "./bindings/Use";

/** From this percentage of a limit the app warns: the account menu, and the bars turn red. */
export const WARN_FROM = 80;

/**
 * "2.0 GB", "444.1 KB", "812 bytes": a size in decimal units, as the daemon writes it
 * (`storage::size`), with a no-break space so a narrow column never splits number from unit.
 */
export function formatBytes(bytes: number): string {
  for (const [unit, name] of [
    [1_000_000_000, "GB"],
    [1_000_000, "MB"],
    [1_000, "KB"],
  ] as const) {
    if (bytes >= unit) return `${(bytes / unit).toFixed(1)}\xa0${name}`;
  }
  return `${bytes}\xa0bytes`;
}

/** How full `use` is in whole percent, rounded down (past 100 once over), or null with no limit. */
export function percentFull(use: Use): number | null {
  return use.limit === null ? null : Math.floor((use.bytes / use.limit) * 100);
}

/** "444.1 KB of 2.0 GB · 22%", or "444.1 KB · no limit" for the server's owner. */
export function useText(use: Use): string {
  const percent = percentFull(use);
  if (use.limit === null || percent === null) return `${formatBytes(use.bytes)} · no limit`;
  return `${formatBytes(use.bytes)} of ${formatBytes(use.limit)} · ${percent}%`;
}

/** "Storage 82%" from `WARN_FROM` percent of the limit, or null: the account menu's warning. */
export function storageWarning(use: Use | null): string | null {
  const percent = use === null ? null : percentFull(use);
  return percent !== null && percent >= WARN_FROM ? `Storage ${percent}%` : null;
}
