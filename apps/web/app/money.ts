import type { UsdNanos } from "./bindings/UsdNanos";

const NANOS_PER_USD = 1e9;
const cents = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
const subCent = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumSignificantDigits: 2,
});

/**
 * Formats integer nanodollars as US dollars for display: "$1,234.50" at a cent or more, and two
 * significant digits below that ("$0.00012"), so a small model call doesn't read as "$0.00".
 */
export function formatUsd(nanos: UsdNanos): string {
  // Display only: the division can round, but the daemon keeps the exact integer.
  const usd = nanos / NANOS_PER_USD;
  return nanos === 0 || Math.abs(usd) >= 0.01 ? cents.format(usd) : subCent.format(usd);
}
