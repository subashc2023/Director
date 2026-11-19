import { useState } from "react";
import { Link } from "react-router";
import type { AgentRole } from "./bindings/AgentRole";
import type { ProviderModel } from "./bindings/ProviderModel";
import { EstimateInfo } from "./estimate-info";
import { MACHINE_PROVIDER, machineLabel } from "./model-picker";
import { formatUsd } from "./money";
import { formatPrice, formatTokens } from "./usage";
import { useShell, type ChatView } from "./shell-state";
import { ContextSections } from "./context-tab";
import { Pending } from "./pending";

/**
 * The chat's model, then its context window and calls. The model and thinking level are changed
 * in the bottom bar's model dropdown (model-menu.tsx); the session's title and creation time are
 * in the top bar.
 */
export function ConfigTab({ view }: { view: ChatView }) {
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
