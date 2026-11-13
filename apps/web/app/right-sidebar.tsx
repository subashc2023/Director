import { Gauge, PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { useState, type ReactNode } from "react";
import type { Effort } from "./bindings/Effort";
import type { ModelCall } from "./bindings/ModelCall";
import type { Policy } from "./bindings/Policy";
import type { ProviderModel } from "./bindings/ProviderModel";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { SessionContext } from "./bindings/SessionContext";
import { contextUsage, usageLabel } from "./context-usage";
import { ESTIMATE_NOTE, EstimateInfo } from "./estimate-info";
import { compactTokens } from "./format";
import { pickable } from "./model-visibility";
import { formatCost } from "./money";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { formatDateTime, formatPrice, formatTokens } from "./usage";
import {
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
  const { models, reloadModels, providers, reloadProviders, setSettings, visibility } = useWorkspace();
  // The provider whose models are listed. Choosing one doesn't change the session: model ids differ
  // per provider, so the session switches when a model is picked.
  const chat = `${view.session?.id ?? "draft"}:${view.provider ?? ""}`;
  const [browsed, setBrowsed] = useState({ chat, id: view.provider });
  if (browsed.chat !== chat) setBrowsed({ chat, id: view.provider });
  const browsedId = browsed.id;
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
  const listed = ready && list.status === "ready" ? list.data : null;
  const current =
    switching || view.model === null ? undefined : listed?.models.find((m) => m.id === view.model);
  const pick = (id: string) => {
    if (browsedId === null) return;
    const picked = listed?.models.find((m) => m.id === id);
    // The thinking level and reply limit carry over when the new model takes them; otherwise
    // they are the defaults.
    const efforts = picked?.efforts ?? [];
    const effort = view.effort !== null && efforts.includes(view.effort) ? view.effort : null;
    const most = picked?.max_output_tokens ?? null;
    const limit = view.maxOutputTokens;
    const maxOutputTokens = limit !== null && (most === null || limit <= most) ? limit : null;
    const config = { model: id, effort, maxOutputTokens };
    view.setConfig(switching ? { provider: browsedId, ...config } : config);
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
      {browsedProvider && (
        <ModelSelect
          models={pickable(
            listed?.models ?? [],
            browsedProvider.id,
            visibility.rules.status === "ready" ? visibility.rules.data : [],
            switching ? null : view.model,
          )}
          grouped={browsedProvider.id === "openrouter"}
          selected={switching ? null : view.model}
          disabled={listed === null}
          onPick={pick}
        />
      )}
      {switching && browsedProvider && ready && (
        <p className="muted small">Pick a model to switch this chat to {browsedProvider.label}.</p>
      )}
      {ready && <Pending what="the model list" state={list} retry={reloadList} />}
      {current && (current.efforts.length > 0 || view.effort !== null) && (
        <>
          <h2>Thinking</h2>
          <EffortSelect model={current} value={view.effort} onPick={(effort) => view.setConfig({ effort })} />
        </>
      )}
      {!switching && view.model !== null && (
        <>
          <h2>Reply length</h2>
          <ReplyLimitSelect
            most={current?.max_output_tokens ?? null}
            value={view.maxOutputTokens}
            onPick={(maxOutputTokens) => view.setConfig({ maxOutputTokens })}
          />
          <p className="muted small">The most a reply may use, thinking included. A reply that reaches it is cut off.</p>
        </>
      )}
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      {listed?.prices_error != null && <p className="muted small">Prices unavailable: {listed.prices_error}</p>}
      {current && <ModelFacts model={current} estimated={browsedProvider?.pricing === "estimated"} />}
      <p className="muted small">Applies from the next call.</p>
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

function modelLabel(model: ProviderModel): string {
  return model.supports_tools === false ? `${model.name} (no tools)` : model.name;
}

const byName = (a: ProviderModel, b: ProviderModel) => a.name.localeCompare(b.name);

/**
 * Every model of a provider in a native select, like the provider's. `selected` null: none is
 * picked yet (the browsed provider isn't the session's), so a disabled placeholder shows. A
 * selected id the list lacks gets an option of its own, so the select never shows another model.
 * `grouped` (OpenRouter): one group per author, the part of the id before the first "/".
 */
function ModelSelect({
  models,
  grouped,
  selected,
  disabled,
  onPick,
}: {
  models: ProviderModel[];
  grouped: boolean;
  selected: string | null;
  disabled: boolean;
  onPick: (id: string) => void;
}) {
  const option = (model: ProviderModel) => (
    <option key={model.id} value={model.id}>
      {modelLabel(model)}
    </option>
  );
  const sorted = [...models].sort(byName);
  const authors = new Map<string, ProviderModel[]>();
  if (grouped) {
    for (const model of sorted) {
      const slash = model.id.indexOf("/");
      const author = slash > 0 ? model.id.slice(0, slash) : "other";
      authors.set(author, [...(authors.get(author) ?? []), model]);
    }
  }
  const unlisted = selected !== null && !models.some((m) => m.id === selected);
  return (
    <select
      className="wide-input"
      aria-label="Model"
      value={selected ?? ""}
      disabled={disabled}
      onChange={(event) => onPick(event.target.value)}
    >
      {selected === null && (
        <option value="" disabled>
          Choose a model
        </option>
      )}
      {unlisted && <option value={selected}>{selected}</option>}
      {grouped
        ? [...authors.keys()].sort().map((author) => (
            <optgroup key={author} label={author}>
              {authors.get(author)?.map(option)}
            </optgroup>
          ))
        : sorted.map(option)}
    </select>
  );
}

const EFFORT_LABELS: Record<Effort, string> = {
  none: "Off",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
};

/**
 * The model's thinking levels, strongest first, after its default (named when the provider says
 * which it is). A level the model doesn't list, set before a model change or through the API,
 * gets an option of its own, so the select never shows another level.
 */
function EffortSelect({
  model,
  value,
  onPick,
}: {
  model: ProviderModel;
  value: Effort | null;
  onPick: (effort: Effort | null) => void;
}) {
  const levels = value !== null && !model.efforts.includes(value) ? [value, ...model.efforts] : model.efforts;
  const fallback = model.default_effort;
  return (
    <select
      className="wide-input"
      aria-label="Thinking"
      value={value ?? ""}
      onChange={(event) => onPick(levels.find((level) => level === event.target.value) ?? null)}
    >
      <option value="">
        {fallback === null ? "Default" : `Default (${EFFORT_LABELS[fallback].toLowerCase()})`}
      </option>
      {levels.map((level) => (
        <option key={level} value={level}>
          {EFFORT_LABELS[level]}
        </option>
      ))}
    </select>
  );
}

/** Mirrors DEFAULT_MAX_OUTPUT_TOKENS in crates/directord/src/chat_completions.rs. */
const DEFAULT_REPLY_LIMIT = 8_192;
/** The limits offered, those below the model's own most (all of them when it doesn't say). */
const REPLY_LIMITS = [4_096, 16_384, 32_768, 65_536, 131_072];

const tokenCount = (tokens: number) => `${tokens.toLocaleString("en-US")} tokens`;

/**
 * The reply limit: the default, then limits up to `most`, the model's own (null when the provider
 * doesn't say). A limit the list lacks, set before a model change or through the API, gets an
 * option of its own, so the select never shows another.
 */
function ReplyLimitSelect({
  most,
  value,
  onPick,
}: {
  most: number | null;
  value: number | null;
  onPick: (tokens: number | null) => void;
}) {
  const limits = new Set(REPLY_LIMITS.filter((tokens) => most === null || tokens < most));
  if (most !== null) limits.add(most);
  if (value !== null) limits.add(value);
  return (
    <select
      className="wide-input"
      aria-label="Reply length"
      value={value ?? ""}
      onChange={(event) => onPick(event.target.value === "" ? null : Number(event.target.value))}
    >
      <option value="">Default ({tokenCount(DEFAULT_REPLY_LIMIT)})</option>
      {[...limits]
        .sort((a, b) => a - b)
        .map((tokens) => (
          <option key={tokens} value={tokens}>
            {tokenCount(tokens)}
            {tokens === most ? " (most)" : ""}
          </option>
        ))}
    </select>
  );
}

/** `estimated`: the provider's prices are OpenRouter's, so the ones shown are an estimate. */
function ModelFacts({ model, estimated }: { model: ProviderModel; estimated: boolean }) {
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
        <dd className="estimate-row">
          {model.prices === null
            ? "unknown"
            : `${formatPrice(model.prices.prompt)} / ${formatPrice(model.prices.completion)}`}
          {estimated && model.prices !== null && <EstimateInfo pricedAs={model.priced_as} />}
        </dd>
      </div>
      {model.priced_as !== null && (
        <div>
          <dt>Priced as</dt>
          <dd>{model.priced_as}</dd>
        </div>
      )}
    </dl>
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
