import { Gauge, PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type { ModelCall } from "./bindings/ModelCall";
import type { ModelEndpoint } from "./bindings/ModelEndpoint";
import type { Policy } from "./bindings/Policy";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ProviderModel } from "./bindings/ProviderModel";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { Route } from "./bindings/Route";
import type { RouteSort } from "./bindings/RouteSort";
import type { SessionContext } from "./bindings/SessionContext";
import { contextUsage, usageLabel } from "./context-usage";
import { compactTokens } from "./format";
import { formatCost } from "./money";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { formatDateTime, formatPrice, formatTokens } from "./usage";
import {
  AUTO_ROUTE,
  policyOf,
  providerReady,
  useLoad,
  useWorkspace,
  type ChatView,
  type Loadable,
} from "./workspace";

const TABS: { id: RightTab; label: string; icon: typeof Gauge }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "context", label: "Context", icon: Gauge },
  { id: "tools", label: "Tools", icon: Wrench },
];

/** The top-right corner while the sidebar is open: the active tab's name. */
export function RightTitle() {
  const { rightTab } = usePrefs();
  return <span className="corner-title">{TABS.find((tab) => tab.id === rightTab)?.label}</span>;
}

/**
 * The right sidebar: a strip of square tabs and the toggle, then the active tab. Collapsed, the
 * strip is a column topped by the toggle; expanded, a row under the top bar ending in it. Either
 * way the toggle is the square at the window's right edge, just under the corner.
 */
export function RightSidebar() {
  const { rightOpen, rightTab } = usePrefs();
  const toggle = (
    <button
      type="button"
      className="square"
      aria-label={rightOpen ? "Collapse the session panel" : "Expand the session panel"}
      title={rightOpen ? "Collapse" : "Expand"}
      aria-expanded={rightOpen}
      aria-controls="right-sidebar"
      onClick={() => (rightOpen ? setPrefs({ rightOpen: false }) : openRight(rightTab))}
    >
      {rightOpen ? <PanelRightClose size={22} aria-hidden="true" /> : <PanelRightOpen size={22} aria-hidden="true" />}
    </button>
  );
  const tabs = TABS.map((tab) => {
    const Icon = tab.icon;
    return (
      <button
        key={tab.id}
        type="button"
        className="square"
        aria-label={tab.label}
        aria-current={rightOpen && tab.id === rightTab ? "true" : undefined}
        title={tab.label}
        onClick={() => openRight(tab.id)}
      >
        <Icon size={22} aria-hidden="true" />
      </button>
    );
  });
  return (
    <>
      <div className="strip" role="toolbar" aria-label="Session panel">
        {rightOpen ? (
          <>
            {tabs}
            <span className="strip-gap" />
            {toggle}
          </>
        ) : (
          <>
            {toggle}
            {tabs}
          </>
        )}
      </div>
      {rightOpen && <RightPanel tab={rightTab} />}
    </>
  );
}

function RightPanel({ tab }: { tab: RightTab }) {
  const { view } = useWorkspace();
  if (view === null) return <p className="panel muted">No chat open.</p>;
  return (
    <div className="panel" role="region" aria-label={TABS.find((t) => t.id === tab)?.label}>
      {tab === "config" && <ConfigTab view={view} />}
      {tab === "context" && <ContextTab view={view} />}
      {tab === "tools" && <ToolsTab view={view} />}
    </div>
  );
}

/** A loading line, or an error with a Retry, for a call the panel depends on. */
function Pending({ what, state, retry }: { what: string; state: Loadable<unknown>; retry?: () => void }) {
  if (state.status === "loading") return <p className="muted">Loading…</p>;
  if (state.status !== "error") return null;
  return (
    <div>
      <p role="alert" className="error">
        Couldn't load {what}: {state.message}
      </p>
      {retry && (
        <button type="button" onClick={retry}>
          Retry
        </button>
      )}
    </div>
  );
}

function ConfigTab({ view }: { view: ChatView }) {
  const { models, reloadModels, providers, reloadProviders, setSettings } = useWorkspace();
  // The provider whose models are listed. Choosing one doesn't change the session: model ids differ
  // per provider, so the session switches when a model is picked.
  const chat = `${view.session?.id ?? "draft"}:${view.provider ?? ""}`;
  const [browsed, setBrowsed] = useState({ chat, id: view.provider });
  if (browsed.chat !== chat) setBrowsed({ chat, id: view.provider });
  const browsedId = browsed.id;
  const sessionProvider = providers.status === "ready" ? providers.data.find((p) => p.id === view.provider) : undefined;
  const browsedProvider = providers.status === "ready" ? providers.data.find((p) => p.id === browsedId) : undefined;
  const ready = browsedProvider !== undefined && providerReady(browsedProvider);
  const switching = browsedId !== view.provider;
  // The session provider's list is the workspace's; another provider's is loaded here.
  const [other, reloadOther] = useLoad<ProviderModels>(
    switching && browsedId !== null && ready ? `/providers/${encodeURIComponent(browsedId)}/models` : null,
    String(ready),
  );
  const list = switching ? other : models;
  const reloadList = switching ? reloadOther : reloadModels;
  const current =
    view.model === null || models.status !== "ready" ? undefined : models.data.models.find((m) => m.id === view.model);
  const commit = (id: string) => {
    if (browsedId === null) return;
    if (switching) view.setConfig({ provider: browsedId, model: id, route: AUTO_ROUTE });
    // A pinned upstream may not serve the new model; sorting applies to any model.
    else if (view.route.kind === "provider") view.setConfig({ model: id, route: AUTO_ROUTE });
    else if (id !== view.model) view.setConfig({ model: id });
  };
  return (
    <>
      <h2>Provider</h2>
      {providers.status === "ready" ? (
        <select
          className="wide-input"
          aria-label="Provider"
          value={browsedId ?? ""}
          onChange={(event) => setBrowsed({ chat, id: event.target.value })}
        >
          {providers.data.map((p) => (
            <option key={p.id} value={p.id}>
              {p.label}
              {providerReady(p) ? "" : " (no key)"}
            </option>
          ))}
        </select>
      ) : (
        <Pending what="the providers" state={providers} retry={reloadProviders} />
      )}
      {switching && browsedProvider && (
        <p className="muted small">Pick a model to switch this chat to {browsedProvider.label}.</p>
      )}
      {browsedProvider && !ready && (
        <p className="muted small">
          No {browsedProvider.label} key:{" "}
          <button type="button" className="link" onClick={() => setSettings("providers")}>
            add one in Settings → Providers
          </button>
          .
        </p>
      )}
      <h2>Model</h2>
      {current ? <ModelFacts model={current} /> : view.model !== null && <p className="muted small">{view.model}</p>}
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      {browsedProvider && (
        <ModelBrowser
          key={browsedProvider.id}
          provider={browsedProvider}
          list={ready ? list : null}
          reload={reloadList}
          selected={switching ? null : view.model}
          onPick={commit}
        />
      )}
      {sessionProvider?.routes && view.model !== null && <RoutePicker key={view.model} view={view} model={view.model} />}
      {view.session !== null && (
        <>
          <h2>Session</h2>
          <dl className="facts stacked">
            <div>
              <dt>Title</dt>
              <dd>{view.session.title}</dd>
            </div>
            <div>
              <dt>Created</dt>
              <dd>{formatDateTime(view.session.created_at)}</dd>
            </div>
          </dl>
        </>
      )}
    </>
  );
}

type ModelSort = "price" | "context" | "name";

const MODEL_SORTS: { by: ModelSort; label: string }[] = [
  { by: "price", label: "Price" },
  { by: "context", label: "Context" },
  { by: "name", label: "Name" },
];

/** Rows drawn at most: the full catalogs run to hundreds of models. */
const MAX_ROWS = 200;

/** Prompt price per 1M tokens in nanos; null when unknown or variable, which sorts last. */
function promptNanos(model: ProviderModel): number | null {
  const price = model.prices?.prompt;
  return price?.kind === "PerMillionTokens" ? price.usd_nanos : null;
}

/** Ascending by `key`, models without one last. */
function byKey(key: (model: ProviderModel) => number | null, sign: 1 | -1) {
  return (a: ProviderModel, b: ProviderModel) => {
    const x = key(a);
    const y = key(b);
    if (x === null || y === null) return x === y ? 0 : x === null ? 1 : -1;
    return sign * (x - y);
  };
}

function sortModels(models: ProviderModel[], by: ModelSort): ProviderModel[] {
  const sorted = [...models];
  if (by === "price") sorted.sort(byKey(promptNanos, 1));
  else if (by === "context") sorted.sort(byKey((m) => m.context_length, -1));
  else sorted.sort((a, b) => a.name.localeCompare(b.name));
  return sorted;
}

/**
 * Every model of a provider: search, sort, and a radio per row. Models that can't take tools or
 * have no price are hidden until "Show all" (a local server's models are free, so they have no
 * price to need). `list` null: the provider has no key, so there is nothing to ask for.
 */
function ModelBrowser({
  provider,
  list,
  reload,
  selected,
  onPick,
}: {
  provider: ProviderInfo;
  list: Loadable<ProviderModels> | null;
  reload: () => void;
  selected: string | null;
  onPick: (id: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [by, setBy] = useState<ModelSort>("price");
  const [showAll, setShowAll] = useState(false);
  if (list === null) return <OtherModel provider={provider} onPick={onPick} />;
  if (list.status !== "ready") {
    return (
      <>
        <Pending what="the model list" state={list} retry={reload} />
        <OtherModel provider={provider} onPick={onPick} />
      </>
    );
  }
  const { models, prices_error } = list.data;
  const needle = query.trim().toLowerCase();
  const shown = models.filter(
    (m) =>
      (showAll || (m.supports_tools !== false && (m.prices !== null || provider.pricing === "free"))) &&
      (needle === "" || m.id.toLowerCase().includes(needle) || m.name.toLowerCase().includes(needle)),
  );
  const rows = sortModels(shown, by);
  return (
    <>
      <div className="row">
        <input
          type="search"
          aria-label="Search models"
          placeholder="Search models"
          value={query}
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => setQuery(event.target.value)}
        />
        <select aria-label="Sort models" value={by} onChange={(event) => setBy(event.target.value as ModelSort)}>
          {MODEL_SORTS.map((sort) => (
            <option key={sort.by} value={sort.by}>
              {sort.label}
            </option>
          ))}
        </select>
      </div>
      <label>
        <input type="checkbox" checked={showAll} onChange={(event) => setShowAll(event.target.checked)} /> Show all
      </label>
      <p className="muted small">
        {shown.length} of {models.length} models
      </p>
      {prices_error !== null && <p className="muted small">Prices unavailable: {prices_error}</p>}
      {provider.pricing === "estimated" && <p className="muted small">Costs are estimates from OpenRouter's prices.</p>}
      {provider.pricing === "free" && <p className="muted small">Local: calls cost nothing.</p>}
      <table className="rows endpoints models">
        <thead>
          <tr>
            <th scope="col">Model</th>
            <th scope="col" className="num" title="Context window, in tokens">
              Context
            </th>
            <th scope="col" className="num" title="Input / output, per 1M tokens">
              $/1M
            </th>
          </tr>
        </thead>
        <tbody>
          {rows.slice(0, MAX_ROWS).map((model) => (
            <tr
              key={model.id}
              title={model.priced_as === null ? model.id : `${model.id} · priced as ${model.priced_as}`}
            >
              <th scope="row">
                <label>
                  <input
                    type="radio"
                    name="model"
                    checked={model.id === selected}
                    onChange={() => onPick(model.id)}
                  />
                  <span className="model-name">
                    {model.name}
                    {model.name !== model.id && <span className="muted small"> {model.id}</span>}
                  </span>
                </label>
              </th>
              <td className="num">{model.context_length === null ? "–" : formatTokens(model.context_length)}</td>
              <td className="num">
                {model.prices === null
                  ? "–"
                  : `${formatPrice(model.prices.prompt)}/${formatPrice(model.prices.completion)}`}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {rows.length > MAX_ROWS && <p className="muted small">Showing the first {MAX_ROWS}; search to narrow.</p>}
      <OtherModel provider={provider} onPick={onPick} />
    </>
  );
}

/**
 * A model id that isn't in the list. Uncontrolled; it commits on the native `change` event (Enter
 * or leaving the field), not per keystroke, since typing a prefix of one model id must not switch
 * to another. Cleared after a pick, so it doesn't claim to be the current model.
 */
function OtherModel({ provider, onPick }: { provider: ProviderInfo; onPick: (id: string) => void }) {
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const element = input.current;
    if (element === null) return;
    const commit = () => {
      const value = element.value.trim();
      element.value = "";
      if (value !== "") onPick(value);
    };
    element.addEventListener("change", commit);
    return () => element.removeEventListener("change", commit);
  }, [onPick]);
  return (
    <>
      <h3>Other model id</h3>
      <input
        ref={input}
        className="wide-input"
        aria-label="Other model id"
        placeholder={provider.model_hint}
        autoComplete="off"
        spellCheck={false}
      />
      <p className="muted small">Applies from the next call.</p>
    </>
  );
}

function ModelFacts({ model }: { model: ProviderModel }) {
  return (
    <dl className="facts stacked">
      <div>
        <dt>Name</dt>
        <dd>{model.name}</dd>
      </div>
      <div>
        <dt>Context</dt>
        <dd>{model.context_length === null ? "unknown" : `${formatTokens(model.context_length)} tokens`}</dd>
      </div>
      <div>
        <dt>Input / output, per 1M tokens</dt>
        <dd>
          {model.prices === null
            ? "unknown"
            : `${formatPrice(model.prices.prompt)} / ${formatPrice(model.prices.completion)}`}
        </dd>
      </div>
    </dl>
  );
}

const SORTS: { by: RouteSort; label: string }[] = [
  { by: "price", label: "Cheapest" },
  { by: "throughput", label: "Fastest" },
  { by: "latency", label: "Lowest latency" },
];

/** "auto", "sort:price" or "provider:fireworks": one radio group covers every kind of route. */
function routeKey(route: Route): string {
  switch (route.kind) {
    case "auto":
      return "auto";
    case "sort":
      return `sort:${route.by}`;
    case "provider":
      return `provider:${route.tag}`;
  }
}

/**
 * Which upstream serves the model: the router's choice, the best by a measure, or one provider
 * picked from the model's endpoints with their prices and recent speed.
 */
function RoutePicker({ view, model }: { view: ChatView; model: string }) {
  const slash = model.indexOf("/");
  const path = `/openrouter/models/${encodeURIComponent(model.slice(0, slash))}/${encodeURIComponent(model.slice(slash + 1))}/endpoints`;
  const [endpoints, reload] = useLoad<ModelEndpoint[]>(slash > 0 ? path : null);
  const selected = routeKey(view.route);
  const choose = (route: Route) => view.setConfig({ route });
  const pinnedMissing =
    view.route.kind === "provider" &&
    endpoints.status === "ready" &&
    !endpoints.data.some((endpoint) => view.route.kind === "provider" && endpoint.tag === view.route.tag);
  return (
    <>
      <h2>Route</h2>
      <div className="segmented compact" role="radiogroup" aria-label="Route">
        <label>
          <input type="radio" name="route" checked={selected === "auto"} onChange={() => choose(AUTO_ROUTE)} />
          Auto
        </label>
        {SORTS.map((sort) => (
          <label key={sort.by}>
            <input
              type="radio"
              name="route"
              checked={selected === `sort:${sort.by}`}
              onChange={() => choose({ kind: "sort", by: sort.by })}
            />
            {sort.label}
          </label>
        ))}
      </div>
      {pinnedMissing && view.route.kind === "provider" && (
        <p role="alert" className="error">
          {view.route.tag} doesn't serve this model.
        </p>
      )}
      {endpoints.status !== "ready" ? (
        <Pending what="the model's providers" state={endpoints} retry={reload} />
      ) : (
        <table className="rows endpoints">
          <thead>
            <tr>
              <th scope="col">Provider</th>
              <th scope="col" className="num" title="Input / output, per 1M tokens">
                $/1M
              </th>
              <th scope="col" className="num" title="Median output speed, last 30 minutes">
                tok/s
              </th>
              <th scope="col" className="num" title="Median time to first token, last 30 minutes">
                Wait
              </th>
            </tr>
          </thead>
          <tbody>
            {endpoints.data.map((endpoint) => (
              <tr key={endpoint.tag} title={endpoint.uptime_1d === null ? undefined : `${endpoint.uptime_1d.toFixed(1)}% up today`}>
                <th scope="row">
                  <label>
                    <input
                      type="radio"
                      name="route"
                      checked={selected === `provider:${endpoint.tag}`}
                      onChange={() => choose({ kind: "provider", tag: endpoint.tag })}
                    />
                    {endpoint.provider}
                    {endpoint.quantization !== null && <span className="muted"> {endpoint.quantization}</span>}
                  </label>
                </th>
                <td className="num">
                  {formatPrice(endpoint.prices.prompt)}/{formatPrice(endpoint.prices.completion)}
                </td>
                <td className="num">
                  {endpoint.throughput_tps_p50 === null ? "–" : Math.round(endpoint.throughput_tps_p50)}
                </td>
                <td className="num">
                  {endpoint.latency_ms_p50 === null ? "–" : `${(endpoint.latency_ms_p50 / 1000).toFixed(1)}s`}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </>
  );
}

function ContextTab({ view }: { view: ChatView }) {
  const { context, models } = useWorkspace();
  if (view.session === null) return <p className="muted">Starts with the first message.</p>;
  if (context.status !== "ready") return <Pending what="the context" state={context} />;
  return (
    <>
      <Window context={context.data} models={models.status === "ready" ? models.data.models : null} />
      <Calls context={context.data} />
    </>
  );
}

/** " · 62% cached": the share of `prompt` tokens read from the cache; empty when it is 0 or unknown. */
function cachedNote(cached: number | null, prompt: number | null): string {
  if (cached === null || cached === 0 || prompt === null || prompt === 0) return "";
  return ` · ${Math.round((cached / prompt) * 100)}% cached`;
}

/** Exact up to 99,999, then "123k": the calls table's columns stay narrow. */
function callTokens(count: number | null): string {
  if (count === null) return "–";
  return count < 100_000 ? count.toLocaleString("en-US") : compactTokens(count);
}

function Window({ context, models }: { context: SessionContext; models: ProviderModel[] | null }) {
  const usage = contextUsage(context, models);
  const rows: { key: string; label: string; tokens: number }[] = [
    { key: "system", label: "System prompt", tokens: context.system_prompt_tokens },
    { key: "tools", label: "Tool definitions", tokens: context.tool_tokens },
    { key: "messages", label: "Messages", tokens: context.message_tokens },
    { key: "reserve", label: "Output reserve", tokens: context.output_reserve_tokens },
  ];
  return (
    <>
      <h2>Context window</h2>
      <p>
        <strong>{usageLabel(usage)} used</strong>
        {usage.length !== null && (
          <span className="muted">
            {" "}
            · {compactTokens(usage.used)} / {compactTokens(usage.length)}
          </span>
        )}
      </p>
      {usage.length !== null && (
        <div
          className="meter"
          role="img"
          aria-label={`${usageLabel(usage)} of the ${compactTokens(usage.length)} token window used`}
        >
          {rows.map((row) => (
            <span
              key={row.key}
              className={`seg seg-${row.key}`}
              style={{ width: `${Math.min(100, (row.tokens / (usage.length ?? 1)) * 100)}%` }}
            />
          ))}
        </div>
      )}
      <table className="rows">
        <tbody>
          {rows.map((row) => (
            <tr key={row.key}>
              <th scope="row">
                <span className={`swatch seg-${row.key}`} aria-hidden="true" />
                {row.label}
              </th>
              <td className="num">{compactTokens(row.tokens)}</td>
              <td className="num muted">{share(row.tokens, usage.length)}</td>
            </tr>
          ))}
          {usage.free !== null && (
            <tr>
              <th scope="row">
                <span className="swatch" aria-hidden="true" />
                Free space
              </th>
              <td className="num">{compactTokens(usage.free)}</td>
              <td className="num muted">{share(usage.free, usage.length)}</td>
            </tr>
          )}
        </tbody>
      </table>
    </>
  );
}

function share(tokens: number, length: number | null): string {
  if (length === null || length === 0) return "";
  const percent = (tokens / length) * 100;
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${percent.toFixed(1)}%`;
}

/** The session's totals, then every model call, newest first. */
function Calls({ context }: { context: SessionContext }) {
  const { calls, spend } = context;
  const { providers } = useWorkspace();
  const estimates = providers.status === "ready" ? providers.data.filter((p) => p.pricing === "estimated") : [];
  const isEstimated = (call: ModelCall) => call.cost !== null && estimates.some((p) => p.id === call.provider);
  if (spend.model_calls === 0) return null;
  const someEstimated = calls.some(isEstimated);
  const unpriced =
    spend.unpriced_calls === 0
      ? undefined
      : `${spend.unpriced_calls} ${spend.unpriced_calls === 1 ? "call" : "calls"} reported no cost`;
  return (
    <>
      <h2>Calls</h2>
      <table className="rows calls">
        <thead>
          <tr>
            <th scope="col">
              <span className="visually-hidden">Step</span>
            </th>
            <th scope="col" className="num">
              In
            </th>
            <th scope="col" className="num">
              Out
            </th>
            <th scope="col" className="num">
              Cost
            </th>
          </tr>
        </thead>
        <tbody>
          <tr className="total">
            <th scope="row">
              Total ({spend.model_calls} {spend.model_calls === 1 ? "call" : "calls"})
              {/* Calls that didn't report their cache count as 0 here, so 0 means unknown. */}
              <span className="muted">{cachedNote(spend.cached_tokens, spend.prompt_tokens)}</span>
            </th>
            <td className="num">{callTokens(spend.prompt_tokens)}</td>
            <td className="num">{callTokens(spend.completion_tokens)}</td>
            <td className="num" title={unpriced ?? (someEstimated ? ESTIMATE_NOTE : undefined)}>
              {unpriced !== undefined ? "≥" : someEstimated ? "≈" : ""}
              {formatCost(spend.total)}
            </td>
          </tr>
          {calls.map((call) => (
            <CallRow key={call.id} call={call} estimated={isEstimated(call)} />
          ))}
        </tbody>
      </table>
      {calls.length < spend.model_calls && (
        <p className="muted small">
          Latest {calls.length} of {spend.model_calls}.
        </p>
      )}
    </>
  );
}

const ESTIMATE_NOTE = "Estimated from OpenRouter's prices";

function CallRow({ call, estimated }: { call: ModelCall; estimated: boolean }) {
  return (
    <tr title={`${call.provider} · ${call.model} · ${formatDateTime(call.created_at)}`}>
      <th scope="row">
        {call.tools.length === 0 ? "Reply" : call.tools.join(", ")}
        <span className="muted">{cachedNote(call.cached_tokens, call.prompt_tokens)}</span>
      </th>
      <td className="num">{callTokens(call.prompt_tokens)}</td>
      <td className="num">{callTokens(call.completion_tokens)}</td>
      <td className="num" title={call.cost === null ? "Cost not reported" : estimated ? ESTIMATE_NOTE : undefined}>
        {call.cost === null ? "–" : `${estimated ? "≈" : ""}${formatCost(call.cost)}`}
      </td>
    </tr>
  );
}

const POLICIES: { id: Policy; label: string }[] = [
  { id: "allow", label: "Allow" },
  { id: "ask", label: "Ask" },
  { id: "deny", label: "Deny" },
];

/**
 * Which toolsets the model is offered, and what each tool may do when called. The "All tools"
 * row and each toolset's row set everything below them at once; their policy shows no choice
 * while the tools below differ.
 */
function ToolsTab({ view }: { view: ChatView }) {
  const { tools, reloadTools } = useWorkspace();
  if (tools.status !== "ready") return <Pending what="the tools" state={tools} retry={reloadTools} />;
  const toolsets = tools.data;
  const hidden = new Set(view.hiddenToolsets);
  const setShown = (ids: string[], shown: boolean) => {
    const next = new Set(hidden);
    for (const id of ids) {
      if (shown) next.delete(id);
      else next.add(id);
    }
    view.setConfig({ hiddenToolsets: [...next].sort() });
  };
  const setPolicy = (names: string[], policy: Policy) =>
    view.setConfig({ toolPolicies: Object.fromEntries(names.map((name) => [name, policy])) });
  const shared = (names: string[]): Policy | null => {
    const policies = new Set(names.map((name) => policyOf(view.toolPolicies, name)));
    return policies.size === 1 ? ([...policies][0] ?? null) : null;
  };
  const allNames = toolsets.flatMap((toolset) => toolset.tools.map((tool) => tool.name));
  return (
    <>
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      <div className="tool-head all">
        <ToolSwitch checked={hidden.size === 0} onChange={(on) => setShown(toolsets.map((t) => t.id), on)}>
          <strong>All tools</strong>
        </ToolSwitch>
        <PolicyPicker name="policy-all" label="All tools" value={shared(allNames)} onChange={(p) => setPolicy(allNames, p)} />
      </div>
      {toolsets.map((toolset) => {
        const names = toolset.tools.map((tool) => tool.name);
        return (
          <section key={toolset.id} className="toolset">
            <div className="tool-head">
              <ToolSwitch checked={!hidden.has(toolset.id)} onChange={(on) => setShown([toolset.id], on)}>
                <strong>{toolset.label}</strong>
                {hidden.has(toolset.id) && <span className="tag">hidden</span>}
              </ToolSwitch>
              <PolicyPicker
                name={`policy-set-${toolset.id}`}
                label={toolset.label}
                value={shared(names)}
                onChange={(p) => setPolicy(names, p)}
              />
            </div>
            <ul className="tool-list">
              {toolset.tools.map((tool) => (
                <li key={tool.name}>
                  <div className="tool-head">
                    <span className="switch-label">
                      <code>{tool.name}</code>
                      <span className="tag">{tool.writes ? "writes" : "reads"}</span>
                    </span>
                    <PolicyPicker
                      name={`policy-${tool.name}`}
                      label={tool.name}
                      value={policyOf(view.toolPolicies, tool.name)}
                      onChange={(p) => setPolicy([tool.name], p)}
                    />
                  </div>
                  <p className="muted small">{tool.description}</p>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </>
  );
}

/** Allow / ask / deny as one radio group; `value` null selects none (the tools below differ). */
function PolicyPicker({
  name,
  label,
  value,
  onChange,
}: {
  name: string;
  label: string;
  value: Policy | null;
  onChange: (policy: Policy) => void;
}) {
  return (
    <div className="segmented compact" role="radiogroup" aria-label={`${label}: when the model calls it`}>
      {POLICIES.map((policy) => (
        <label key={policy.id}>
          <input type="radio" name={name} checked={value === policy.id} onChange={() => onChange(policy.id)} />
          {policy.label}
        </label>
      ))}
    </div>
  );
}

function ToolSwitch({
  checked,
  onChange,
  children,
}: {
  checked: boolean;
  onChange: (on: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="switch">
      <input type="checkbox" role="switch" checked={checked} onChange={(event) => onChange(event.target.checked)} />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
