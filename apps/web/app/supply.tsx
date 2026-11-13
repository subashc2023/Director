import { Suspense, type ReactNode } from "react";
import { Await, isRouteErrorResponse, Link, useRevalidator } from "react-router";
import type { Price } from "./bindings/Price";
import type { TokenPrices } from "./bindings/TokenPrices";
import type { UsdNanos } from "./bindings/UsdNanos";
import { formatUsd } from "./money";

/** What one section of a page got: its data, or the message to show in its place. */
export type Settled<T> = { ok: true; data: T } | { ok: false; error: string };

/** Never rejects, so one failed call can't blank the sections that worked. */
export async function settle<T>(call: Promise<T>): Promise<Settled<T>> {
  try {
    return { ok: true, data: await call };
  } catch (error) {
    return { ok: false, error: error instanceof Error ? error.message : String(error) };
  }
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
    ? `/supply/models/${parts.map(encodeURIComponent).join("/")}`
    : null;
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

/** A route's own error screen, so the nav stays when only this page's call failed. */
export function RouteError({ title, error }: { title: string; error: unknown }) {
  const { revalidate, state } = useRevalidator();
  const message = isRouteErrorResponse(error)
    ? `${error.status} ${error.statusText}`
    : error instanceof Error
      ? error.message
      : String(error);
  return (
    <>
      <h1>{title}</h1>
      <p role="alert" className="error">
        {message}
      </p>
      <button type="button" onClick={() => void revalidate()} disabled={state !== "idle"}>
        Retry
      </button>
    </>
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
