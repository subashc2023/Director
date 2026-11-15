import { Link } from "react-router";
import { api } from "../api";
import type { ModelEndpoint } from "../bindings/ModelEndpoint";
import { RouteError } from "../load";
import { formatPercent, formatTokens, PriceCell, priceNote } from "../usage";
import type { Route } from "./+types/openrouter-model";

export const handle = { title: "OpenRouter · Model" };

export async function clientLoader({ params }: Route.ClientLoaderArgs) {
  const id = `${params.author}/${params.slug}`;
  const path = `/openrouter/models/${encodeURIComponent(params.author)}/${encodeURIComponent(params.slug)}/endpoints`;
  return { id, endpoints: await api<ModelEndpoint[]>(path) };
}

export default function OpenRouterModel({ loaderData }: Route.ComponentProps) {
  const { id, endpoints } = loaderData;
  const hasPerformance = endpoints.some((e) => e.latency_ms_p50 !== null || e.throughput_tps_p50 !== null);
  return (
    <div className="wide">
      <h2>{id}</h2>
      <p className="muted">
        Providers serving this model. Prices are US dollars per million tokens.{" "}
        <Link to="/providers/openrouter/models">Back to models</Link>
      </p>
      {endpoints.length === 0 ? (
        <p>No provider serves this model right now.</p>
      ) : (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Provider</th>
                <th>Quantization</th>
                <th className="num">Input</th>
                <th className="num">Output</th>
                <th className="num">Cache read</th>
                <th className="num">Context</th>
                <th className="num">Max output</th>
                <th className="num">Uptime 30 min</th>
                <th className="num">Uptime 1 day</th>
                <th className="num">First token (ms)</th>
                <th className="num">Tokens/s</th>
              </tr>
            </thead>
            <tbody>
              {endpoints.map((endpoint, index) => (
                <tr key={`${endpoint.provider}/${endpoint.tag}/${index}`}>
                  <td>
                    {endpoint.provider}
                    {endpoint.status !== 0 && <span className="tag">status {endpoint.status}</span>}
                    <br />
                    <small className="muted">{endpoint.tag}</small>
                  </td>
                  <td>{endpoint.quantization ?? "–"}</td>
                  <td className="num">
                    <PriceCell price={endpoint.prices.prompt} note={priceNote(endpoint.prices)} />
                  </td>
                  <td className="num">
                    <PriceCell price={endpoint.prices.completion} />
                  </td>
                  <td className="num">
                    <PriceCell price={endpoint.prices.cache_read} />
                  </td>
                  <td className="num">{formatTokens(endpoint.context_length)}</td>
                  <td className="num">
                    {endpoint.max_completion_tokens === null ? "–" : formatTokens(endpoint.max_completion_tokens)}
                  </td>
                  <td className="num">{formatPercent(endpoint.uptime_30m)}</td>
                  <td className="num">{formatPercent(endpoint.uptime_1d)}</td>
                  <td className="num">{endpoint.latency_ms_p50 === null ? "–" : Math.round(endpoint.latency_ms_p50)}</td>
                  <td className="num">
                    {endpoint.throughput_tps_p50 === null ? "–" : Math.round(endpoint.throughput_tps_p50)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {!hasPerformance && endpoints.length > 0 && (
        <p className="muted">
          OpenRouter reports first-token time and speed only to callers with a key, and only when a
          provider had traffic in the last 30 minutes. Add an OpenRouter API key in Settings →
          Providers to see them.
        </p>
      )}
    </div>
  );
}

export function ErrorBoundary({ error, params }: Route.ErrorBoundaryProps) {
  return <RouteError title={`${params.author}/${params.slug}`} error={error} />;
}
