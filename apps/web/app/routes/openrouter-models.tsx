import { useState } from "react";
import { Link } from "react-router";
import { api } from "../api";
import type { ModelCatalog } from "../bindings/ModelCatalog";
import { RouteError } from "../load";
import { formatTokens, modelPath, PriceCell, priceNote } from "../usage";
import type { Route } from "./+types/openrouter-models";

export const handle = { title: "OpenRouter · Models" };

export function clientLoader(): Promise<ModelCatalog> {
  return api<ModelCatalog>("/openrouter/models");
}

export default function OpenRouterModels({ loaderData }: Route.ComponentProps) {
  const [filter, setFilter] = useState("");
  const needle = filter.trim().toLowerCase();
  const models = loaderData.models.filter(
    (model) => model.id.toLowerCase().includes(needle) || model.name.toLowerCase().includes(needle),
  );

  return (
    <div className="wide">
      <p className="muted">
        Prices are US dollars per million tokens. <Link to="/providers/openrouter">Back to OpenRouter</Link>
      </p>
      <div className="row">
        <input
          type="search"
          aria-label="Filter models"
          placeholder="Filter by name or ID"
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
        />
      </div>
      <p className="muted">
        {models.length} of {loaderData.models.length} models
      </p>
      {loaderData.skipped.length > 0 && (
        <details>
          <summary>
            {loaderData.skipped.length} catalog {loaderData.skipped.length === 1 ? "entry" : "entries"} couldn't
            be read and {loaderData.skipped.length === 1 ? "is" : "are"} left out
          </summary>
          <ul>
            {loaderData.skipped.map((skipped, index) => (
              <li key={index}>
                <code>{skipped.id}</code>: {skipped.reason}
              </li>
            ))}
          </ul>
        </details>
      )}
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Model</th>
              <th className="num">Input</th>
              <th className="num">Output</th>
              <th className="num">Cache read</th>
              <th className="num">Context</th>
            </tr>
          </thead>
          <tbody>
            {models.map((model) => {
              const path = modelPath(model.id);
              const note = priceNote(model.prices);
              return (
                <tr key={model.id}>
                  <td>
                    {path === null ? model.name : <Link to={path}>{model.name}</Link>}
                    <br />
                    <small className="muted">{model.id}</small>
                  </td>
                  <td className="num">
                    <PriceCell price={model.prices.prompt} note={note} />
                  </td>
                  <td className="num">
                    <PriceCell price={model.prices.completion} />
                  </td>
                  <td className="num">
                    <PriceCell price={model.prices.cache_read} />
                  </td>
                  <td className="num">{formatTokens(model.context_length)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Models" error={error} />;
}
