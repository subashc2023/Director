import { PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Link } from "react-router";
import { api } from "./api";
import type { AgentRole } from "./bindings/AgentRole";
import type { ModelCall } from "./bindings/ModelCall";
import type { NextRequest } from "./bindings/NextRequest";
import type { Policy } from "./bindings/Policy";
import type { ProviderModel } from "./bindings/ProviderModel";
import type { SessionContext } from "./bindings/SessionContext";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import { contextUsage, meterRows, usageLabel } from "./context-usage";
import { ESTIMATE_NOTE, EstimateInfo } from "./estimate-info";
import { compactTokens } from "./format";
import { errorText } from "./load";
import { MACHINE_PROVIDER, machineLabel } from "./model-picker";
import { formatCost, formatUsd } from "./money";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { formatDateTime, formatPrice, formatTokens } from "./usage";
import { MCP_PREFIX, policyOf, useShell, type ChatView, type Loadable } from "./shell-state";
import { HARNESS_LABELS, harnessOf } from "./harnesses";

const TABS: { id: RightTab; label: string; icon: typeof Wrench }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "tools", label: "Tools", icon: Wrench },
];

/**
 * The top-right corner: the active tab's name while the sidebar is open, and the expand/collapse
 * toggle at the window's right edge, which fills the corner's square while the sidebar is collapsed.
 */
export function RightCorner() {
  const { rightOpen, rightTab } = usePrefs();
  return (
    <>
      {rightOpen && <span className="corner-title">{TABS.find((tab) => tab.id === rightTab)?.label}</span>}
      <button
        type="button"
        className="square right-toggle"
        aria-label={rightOpen ? "Collapse the session panel" : "Expand the session panel"}
        title={rightOpen ? "Collapse" : "Expand"}
        aria-expanded={rightOpen}
        aria-controls="right-sidebar"
        onClick={() => (rightOpen ? setPrefs({ rightOpen: false }) : openRight(rightTab))}
      >
        {rightOpen ? <PanelRightClose size={22} aria-hidden="true" /> : <PanelRightOpen size={22} aria-hidden="true" />}
      </button>
    </>
  );
}

/**
 * The right sidebar: a strip of square tabs, then the active tab. Collapsed, the strip is a
 * column; expanded, a row under the top bar.
 */
export function RightSidebar() {
  const { rightOpen, rightTab } = usePrefs();
  return (
    <>
      <div className="strip" role="toolbar" aria-label="Session panel">
        {TABS.map((tab) => {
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
        })}
      </div>
      {rightOpen && <RightPanel tab={rightTab} />}
    </>
  );
}

function RightPanel({ tab }: { tab: RightTab }) {
  const { view } = useShell();
  if (view === null) return <p className="panel muted">No chat open.</p>;
  // Keyed by chat, so what was typed or shown for one (a budget, the next request) isn't shown for
  // the next; the open tab is a pref, and stays.
  return (
    <div
      key={view.session?.id ?? "new"}
      className="panel"
      role="region"
      aria-label={TABS.find((t) => t.id === tab)?.label}
    >
      {tab === "config" && <ConfigTab view={view} />}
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

/**
 * The chat's model, then its context window and calls. The model and thinking level are changed
 * in the bottom bar's model dropdown (model-menu.tsx); the session's title and creation time are
 * in the top bar.
 */
function ConfigTab({ view }: { view: ChatView }) {
  const { models, reloadModels, providers, modelMachines } = useShell();
  const provider = providers.status === "ready" ? providers.data.find((p) => p.id === view.provider) : undefined;
  const onMachine = view.provider === MACHINE_PROVIDER;
  const machine =
    onMachine && modelMachines.status === "ready"
      ? modelMachines.data.find((m) => m.id === view.modelMachineId)
      : undefined;
  const providerLabel = onMachine
    ? machine === undefined
      ? "an unavailable machine"
      : machineLabel(machine)
    : (provider?.label ?? view.provider ?? "");
  const listed = models.status === "ready" ? models.data : null;
  const current = listed?.models.find((m) => m.id === view.model);
  return (
    <>
      {view.session?.role != null && <AgentSection view={view} />}
      <h2>Model</h2>
      {onMachine && view.modelMachineId === null ? (
        <p className="muted">This chat's model was on a machine that was removed; pick another.</p>
      ) : current ? (
        <ModelFacts model={current} provider={providerLabel} estimated={provider?.pricing === "estimated"} />
      ) : listed !== null && view.model !== null ? (
        <p className="muted">
          {view.model} isn't in {providerLabel}'s model list.
        </p>
      ) : (
        <Pending what="the model list" state={models} retry={reloadModels} />
      )}
      {listed?.prices_error != null && <p className="muted small">Prices unavailable: {listed.prices_error}</p>}
      <ContextSections view={view} />
    </>
  );
}

export const ROLE_NAMES: Record<AgentRole, string> = { foreman: "Director", manager: "Manager", worker: "Worker" };

/**
 * An agent's place and money: its role and who hired it, its budget (editable), what it and its
 * agents spent and what's left, and the agents it hired. Every chat nobody hired is a chat with
 * the Director, whose budget is an allowance per message from you (budget.rs), and which shows
 * no role: they all have the same one.
 */
function AgentSection({ view }: { view: ChatView }) {
  const { sessions, context } = useShell();
  const session = view.session;
  const [budget, setBudget] = useState<string | null>(null);
  if (session === null || session.role === null) return null;
  const director = session.parent_id === null;
  const all = sessions.status === "ready" ? sessions.data : [];
  const hirer = all.find((s) => s.id === session.parent_id);
  const hired = all.filter((s) => s.parent_id === session.id).sort((a, b) => a.id - b.id);
  const money = context.status === "ready" ? context.data.agent : null;
  const typed = budget === null ? null : Number(budget);
  const nanos = typed === null || !Number.isFinite(typed) ? null : Math.round(typed * 1e9);
  return (
    <>
      <h2>{director ? "Director" : "Agent"}</h2>
      <dl className="facts stacked">
        {!director && (
          <div>
            <dt>Role</dt>
            <dd>
              {ROLE_NAMES[session.role]}
              {hirer !== undefined && (
                <>
                  , hired by <Link to={`/chat/${hirer.id}`}>{hirer.title}</Link>
                </>
              )}
            </dd>
          </div>
        )}
        {session.agent_type !== null && (
          <div>
            <dt>Type</dt>
            <dd>{session.agent_type}</dd>
          </div>
        )}
        <div>
          <dt>{director ? "Per message, for it and its agents" : "Budget, for it and its agents"}</dt>
          <dd>
            <form
              className="budget-form"
              onSubmit={(event) => {
                event.preventDefault();
                if (nanos === null || nanos <= 0) return;
                view.setConfig({ budget: nanos });
                setBudget(null);
              }}
            >
              <input
                type="number"
                min="0.01"
                step="0.01"
                inputMode="decimal"
                aria-label={director ? "Allowance per message in dollars" : "Budget in dollars"}
                value={budget ?? (session.budget === null ? "" : String(session.budget / 1e9))}
                onChange={(event) => setBudget(event.target.value)}
              />
              {budget !== null && (
                <button type="submit" disabled={nanos === null || nanos <= 0}>
                  Save
                </button>
              )}
            </form>
          </dd>
        </div>
        {money !== null && (
          <div>
            <dt>{director ? "Spent since your message / left" : "Spent / left"}</dt>
            <dd>
              {formatUsd(money.spent)} / {formatUsd(money.left)}
              {money.capped_by !== null && (
                <span className="muted small"> (capped by {money.capped_by.title})</span>
              )}
            </dd>
          </div>
        )}
      </dl>
      {hired.length > 0 && (
        <>
          <h3>Its agents</h3>
          <ul className="agent-list">
            {hired.map((agent) => (
              <li key={agent.id}>
                <Link to={`/chat/${agent.id}`}>{agent.title}</Link>{" "}
                <span className="muted small">
                  {agent.role === null ? "" : ROLE_NAMES[agent.role]}
                  {agent.running ? ", working" : agent.paused !== null ? ", paused" : ""}
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
    </>
  );
}

/** `estimated`: the provider's prices are OpenRouter's, so the ones shown are an estimate. */
function ModelFacts({ model, provider, estimated }: { model: ProviderModel; provider: string; estimated: boolean }) {
  return (
    <dl className="facts stacked">
      <div>
        <dt>Provider</dt>
        <dd>{provider}</dd>
      </div>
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

/** The context window the next call would use, and the session's model calls. */
function ContextSections({ view }: { view: ChatView }) {
  const { context } = useShell();
  if (view.session === null) {
    return (
      <>
        <h2>Context window</h2>
        <p className="muted">Starts with the first message.</p>
      </>
    );
  }
  const harness = harnessOf(view.provider);
  if (harness !== undefined) {
    return (
      <>
        <h2>Context window</h2>
        <p className="muted">{HARNESS_LABELS[harness]} manages its own.</p>
      </>
    );
  }
  if (context.status !== "ready") return <Pending what="the context" state={context} />;
  return (
    <>
      <Window context={context.data} running={view.running} onCompact={view.compact} />
      <Calls context={context.data} />
      <Raw sessionId={view.session.id} />
    </>
  );
}

/** The exact body of the session's next model call, on demand, and the chat as a file. */
function Raw({ sessionId }: { sessionId: number }) {
  const [request, setRequest] = useState<NextRequest | null>(null);
  const [error, setError] = useState<string | null>(null);
  async function show() {
    setError(null);
    try {
      setRequest(await api<NextRequest>(`/sessions/${sessionId}/request`));
    } catch (cause) {
      setError(errorText(cause));
    }
  }
  return (
    <>
      <h2>Next request</h2>
      <p className="compact-row">
        {request === null ? (
          <button type="button" onClick={() => void show()}>
            Show
          </button>
        ) : (
          <button type="button" onClick={() => setRequest(null)}>
            Hide
          </button>
        )}
        <a href={`/api/sessions/${sessionId}/export`} download>
          Export chat
        </a>
      </p>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {request !== null && (
        <pre className="raw-request" aria-label={`Body sent to ${request.provider}`}>
          {JSON.stringify(request.body, null, 2)}
        </pre>
      )}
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

/**
 * What the next call sends, as a meter of one row per 256k tokens of the window or less
 * (`meterRows`) and a table, then where the conversation compacts and a button to do it now. A
 * row the context hasn't reached is drawn as a thin line.
 */
function Window({
  context,
  running,
  onCompact,
}: {
  context: SessionContext;
  running: boolean;
  onCompact: () => void;
}) {
  const usage = contextUsage(context);
  const rows: { key: string; label: string; tokens: number }[] = [
    { key: "system", label: "System prompt", tokens: context.system_prompt_tokens },
    { key: "tools", label: "Tool definitions", tokens: context.tool_tokens },
    { key: "messages", label: "Messages", tokens: context.message_tokens },
  ];
  return (
    <>
      <h2>Context window</h2>
      <p>
        <strong>{usageLabel(usage)} used</strong>
        <span className="muted">
          {" "}
          · {compactTokens(usage.used)} / {compactTokens(usage.length)}
          {usage.assumed && " (assumed)"}
        </span>
      </p>
      {usage.length > 0 && (
        <div
          className="meter"
          role="img"
          aria-label={`${usageLabel(usage)} of the ${compactTokens(usage.length)} token window used`}
        >
          {meterRows(usage.length, rows).map((segments, i) => (
            <div key={i} className={segments.some((s) => s.width > 0) ? "meter-row" : "meter-row empty"}>
              {segments.map(({ part, width }) => (
                <span key={part.key} className={`seg seg-${part.key}`} style={{ width: `${width}%` }} />
              ))}
            </div>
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
          <tr>
            <th scope="row">
              <span className="swatch" aria-hidden="true" />
              Free space
            </th>
            <td className="num">{compactTokens(usage.free)}</td>
            <td className="num muted">{share(usage.free, usage.length)}</td>
          </tr>
        </tbody>
      </table>
      <p className="compact-row">
        <span className="muted">Compacts at {compactTokens(context.compact_at_tokens)}</span>
        <button type="button" disabled={running} onClick={onCompact}>
          Compact now
        </button>
      </p>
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
  const { providers } = useShell();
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
        {call.summary ? "Summary" : call.tools.length === 0 ? "Reply" : call.tools.join(", ")}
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
 * Which toolsets the model is offered, and what each tool may do when called: the built-in ones,
 * then the MCP servers' on the chat's machine, as it last reported them. The "All tools" row and
 * each toolset's row set everything below them at once; their policy shows no choice while the
 * tools below differ. A toolset of one tool has its picker on the toolset's row only. In a chat
 * with the Director they're the Director's, for every chat; a No memory chat's memory toolsets
 * stay off.
 */
function ToolsTab({ view }: { view: ChatView }) {
  const { tools, reloadTools, machines } = useShell();
  if (tools.status !== "ready") return <Pending what="the tools" state={tools} retry={reloadTools} />;
  const machine =
    machines.status === "ready" ? machines.data.machines.find((m) => m.id === view.machineId) : undefined;
  const mcp: ToolsetInfo[] = (machine?.mcp ?? [])
    .filter((server) => server.tools.length > 0)
    .map((server) => ({
      id: `${MCP_PREFIX}${server.name}`,
      label: server.name,
      needs_folder: false,
      hirers_only: false,
      directors_only: false,
      // An MCP tool may do anything; the model's description of it isn't UI copy.
      tools: server.tools.map((name) => ({ name, summary: "", writes: true })),
    }));
  const toolsets = [...tools.data, ...mcp];
  const hidden = new Set(view.hiddenToolsets);
  const locked = new Set(view.lockedToolsets);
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
      {view.sharedTools && <p className="muted small">For every chat with the Director.</p>}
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
              <ToolSwitch
                checked={!hidden.has(toolset.id) && !locked.has(toolset.id)}
                disabled={locked.has(toolset.id)}
                onChange={(on) => setShown([toolset.id], on)}
              >
                <strong>{toolset.label}</strong>
                {toolset.id.startsWith(MCP_PREFIX) && <span className="tag">MCP</span>}
                {locked.has(toolset.id) ? (
                  <span className="tag">no memory</span>
                ) : (
                  hidden.has(toolset.id) && <span className="tag">hidden</span>
                )}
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
                    {toolset.tools.length > 1 && (
                      <PolicyPicker
                        name={`policy-${tool.name}`}
                        label={tool.name}
                        value={policyOf(view.toolPolicies, tool.name)}
                        onChange={(p) => setPolicy([tool.name], p)}
                      />
                    )}
                  </div>
                  {tool.summary && <p className="muted small">{tool.summary}</p>}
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
  disabled = false,
  onChange,
  children,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="switch">
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
