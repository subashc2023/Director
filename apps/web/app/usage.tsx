import type { PeriodSpend } from "./bindings/PeriodSpend";
import type { Price } from "./bindings/Price";
import type { UsdNanos } from "./bindings/UsdNanos";
import { formatUsd } from "./money";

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

/** "272K", "1M": a token count in the units OpenRouter lists context lengths in. */
export function formatTokens(count: number): string {
  if (count >= 1_000_000) return `${Number((count / 1_000_000).toFixed(2))}M`;
  if (count >= 1000) return `${Math.round(count / 1000)}K`;
  return String(count);
}

/** A spend's four periods, as table cells: today, this week, this month, all time. */
export function SpendCells({ spend }: { spend: PeriodSpend }) {
  return (
    <>
      <td className="num">{formatUsd(spend.today)}</td>
      <td className="num">{formatUsd(spend.this_week)}</td>
      <td className="num">{formatUsd(spend.this_month)}</td>
      <td className="num">{formatUsd(spend.all_time)}</td>
    </>
  );
}

export function formatDateTime(iso: string | null): string {
  return iso === null ? "–" : new Date(iso).toLocaleString();
}
