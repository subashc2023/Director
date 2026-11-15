import { Suspense, type ReactNode } from "react";
import { Await, Link, useRevalidator } from "react-router";
import type { PeriodSpend } from "./bindings/PeriodSpend";
import type { Price } from "./bindings/Price";
import type { TokenPrices } from "./bindings/TokenPrices";
import type { UsdNanos } from "./bindings/UsdNanos";
import type { Settled } from "./load";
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

/** The note under a price: only what the number alone would hide. */
export function priceNote(prices: TokenPrices): string | null {
  return prices.higher_above_prompt_tokens === null
    ? null
    : `higher above ${formatTokens(prices.higher_above_prompt_tokens)} tokens`;
}

/** The page for a model ID (`author/slug`), or null for anything else, e.g. a router alias. */
export function modelPath(id: string): string | null {
  const parts = id.split("/");
  return parts.length === 2 && parts.every((part) => part !== "")
    ? `/providers/openrouter/models/${parts.map(encodeURIComponent).join("/")}`
    : null;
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

export function formatPercent(value: number | null): string {
  return value === null ? "–" : `${value.toFixed(1)}%`;
}

export function formatDateTime(iso: string | null): string {
  return iso === null ? "–" : new Date(iso).toLocaleString();
}

export function ModelLink({ id }: { id: string }) {
  const path = modelPath(id);
  return path === null ? <>{id}</> : <Link to={path}>{id}</Link>;
}

/** A page section that loads on its own: a heading, then its data or its error with a Retry. */
export function Section<T>({
  title,
  result,
  children,
}: {
  title: string;
  result: Promise<Settled<T>>;
  children: (data: T) => ReactNode;
}) {
  return (
    <section>
      <h2>{title}</h2>
      <Suspense fallback={<p className="muted">Loading…</p>}>
        <Await resolve={result}>
          {(settled) => (settled.ok ? children(settled.data) : <SectionError message={settled.error} />)}
        </Await>
      </Suspense>
    </section>
  );
}

function SectionError({ message }: { message: string }) {
  const { revalidate, state } = useRevalidator();
  return (
    <div className="row">
      <p role="alert" className="error">
        {message}
      </p>
      <button type="button" onClick={() => void revalidate()} disabled={state !== "idle"}>
        Retry
      </button>
    </div>
  );
}

/** Table cell content for one price, with its note when the number alone would mislead. */
export function PriceCell({ price, note }: { price: Price | null; note?: string | null }) {
  if (price === null) return <>–</>;
  const label = formatPrice(price);
  return (
    <>
      {price.kind === "Variable" || label === "free" ? <span className="tag">{label}</span> : label}
      {note ? <small className="muted"> {note}</small> : null}
    </>
  );
}
