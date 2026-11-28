import type { Price } from "./bindings/Price";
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

const NANOS_PER_CENT = 1e7;
const twoDigits = new Intl.NumberFormat("en-US", { maximumSignificantDigits: 2 });

/**
 * Formats what model calls cost: in cents to two significant digits under a dollar ("0.026¢",
 * "12¢"), so a small cost has no run of zeros, and as dollars from a dollar up ("$1.23"). Balances
 * and prices use `formatUsd`.
 */
export function formatCost(nanos: UsdNanos): string {
  // Rounded first, so 99.6¢ becomes "$1.00" rather than "100¢".
  const roundedCents = Number((nanos / NANOS_PER_CENT).toPrecision(2));
  return Math.abs(roundedCents) < 100 ? `${twoDigits.format(roundedCents)}¢` : cents.format(nanos / NANOS_PER_USD);
}

const perMillion = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  minimumFractionDigits: 2,
  maximumFractionDigits: 4,
});

/** "$3.00", "$0.0833", "free", or "varies", for a price per million tokens. */
export function formatPrice(price: Price): string {
  if (price.kind === "Variable") return "varies";
  const nanos: UsdNanos = price.usd_nanos;
  if (nanos === 0) return "free";
  // Below $0.0001 four decimals would read as "$0.00"; show two significant digits instead.
  return nanos < 100_000 ? formatUsd(nanos) : perMillion.format(nanos / 1e9);
}
