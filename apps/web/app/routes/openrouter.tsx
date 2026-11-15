import { Link, useNavigate } from "react-router";
import { api } from "../api";
import type { ActivitySummary } from "../bindings/ActivitySummary";
import type { Balance } from "../bindings/Balance";
import type { Budget } from "../bindings/Budget";
import type { ByokKeys } from "../bindings/ByokKeys";
import type { KeyStatus } from "../bindings/KeyStatus";
import { formatUsd } from "../money";
import { settle } from "../load";
import { useShell } from "../shell-state";
import { formatDateTime, ModelLink, Section, SpendCells } from "../usage";
import type { Route } from "./+types/openrouter";

/**
 * What OpenRouter lets one team spend with its keys, `?team=<id>` or the personal team, read
 * live; reached from Settings → Providers. Each section is its own call and shows its own error,
 * e.g. "Set OPENROUTER_MANAGEMENT_KEY and restart directord". The loader returns promises that
 * never reject, so the page renders at once and each section fills in as its call finishes.
 */
export const handle = { title: "OpenRouter" };

export function clientLoader({ request }: Route.ClientLoaderArgs) {
  const asked = new URL(request.url).searchParams.get("team");
  const query = asked === null ? "" : `?team=${encodeURIComponent(asked)}`;
  return {
    team: asked === null ? null : Number(asked),
    balance: settle(api<Balance>(`/openrouter/balance${query}`)),
    key: settle(api<KeyStatus>(`/openrouter/key${query}`)),
    activity: settle(api<ActivitySummary>(`/openrouter/activity${query}`)),
    byok: settle(api<ByokKeys>(`/openrouter/byok${query}`)),
  };
}

export default function OpenRouter({ loaderData }: Route.ComponentProps) {
  const { teams } = useShell();
  const navigate = useNavigate();
  // A team's keys are for its org's owners and admins.
  const managed = teams.status === "ready" ? teams.data.filter((team) => team.manages) : [];
  const shown = loaderData.team ?? managed[0]?.id ?? null;
  return (
    <div className="wide">
      {managed.length > 1 && shown !== null && (
        <label className="team-select">
          Team
          <select
            value={shown}
            onChange={(event) => void navigate(`/providers/openrouter?team=${event.target.value}`)}
          >
            {managed.map((team) => (
              <option key={team.id} value={team.id}>
                {team.label}
              </option>
            ))}
          </select>
        </label>
      )}
      <p className="muted">
        What OpenRouter lets this team spend, read live. <Link to="/providers/openrouter/models">Models and prices</Link>
      </p>

      <Section title="Balance" result={loaderData.balance}>
        {(balance) => (
          <dl className="facts">
            <Fact label="Remaining" value={formatUsd(balance.remaining)} strong />
            <Fact label="Purchased" value={formatUsd(balance.purchased)} />
            <Fact label="Used" value={formatUsd(balance.used)} />
          </dl>
        )}
      </Section>

      <Section title="This key" result={loaderData.key}>
        {(key) => (
          <>
            <p>
              <code>{key.label}</code>
              {key.is_free_tier && <span className="tag">free tier</span>}
            </p>
            <div className="table-scroll">
              <table>
                <thead>
                  <tr>
                    <th>Spend</th>
                    <th className="num">Today</th>
                    <th className="num">This week</th>
                    <th className="num">This month</th>
                    <th className="num">All time</th>
                  </tr>
                </thead>
                <tbody>
                  <tr>
                    <th scope="row">OpenRouter credits</th>
                    <SpendCells spend={key.spend} />
                  </tr>
                  <tr>
                    <th scope="row">Your own provider keys (BYOK)</th>
                    <SpendCells spend={key.byok_spend} />
                  </tr>
                </tbody>
              </table>
            </div>
            <dl className="facts">
              <Fact
                label="Key limit"
                value={
                  key.limit === null
                    ? "none"
                    : `${formatUsd(key.limit.remaining)} left of ${formatUsd(key.limit.limit)}` +
                      (key.limit.reset ? `, resets ${key.limit.reset}` : "") +
                      (key.limit.includes_byok ? ", counts BYOK" : "")
                }
              />
              <Fact
                label="Free-model requests today"
                value={`${key.free_model_requests_today.used} of ${key.free_model_requests_today.limit}`}
              />
            </dl>
            <h3>Budgets</h3>
            {key.budgets.length === 0 ? (
              <p className="muted">Nothing is budgeted.</p>
            ) : (
              <>
                <p className="muted">In the order OpenRouter enforces them.</p>
                <BudgetTable budgets={key.budgets} blocking={key.effective_budget} />
              </>
            )}
          </>
        )}
      </Section>

      <Section title="Last 30 days by model" result={loaderData.activity}>
        {(activity) =>
          activity.by_model.length === 0 ? (
            <p className="muted">No activity in the last 30 completed UTC days.</p>
          ) : (
            <>
              <p className="muted">
                {activity.first_day} to {activity.last_day} (UTC), highest spend first.
              </p>
              <div className="table-scroll">
                <table>
                  <thead>
                    <tr>
                      <th>Model</th>
                      <th className="num">Spend</th>
                      <th className="num">BYOK spend</th>
                      <th className="num">Requests</th>
                      <th className="num">Prompt tokens</th>
                      <th className="num">Completion tokens</th>
                      <th className="num">Reasoning tokens</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activity.by_model.map((usage) => (
                      <tr key={usage.model}>
                        <td>
                          <ModelLink id={usage.model} />
                        </td>
                        <td className="num">{formatUsd(usage.spend)}</td>
                        <td className="num">{formatUsd(usage.byok_spend)}</td>
                        <td className="num">{usage.requests.toLocaleString()}</td>
                        <td className="num">{usage.prompt_tokens.toLocaleString()}</td>
                        <td className="num">{usage.completion_tokens.toLocaleString()}</td>
                        <td className="num">{usage.reasoning_tokens.toLocaleString()}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </>
          )
        }
      </Section>

      <Section title="Your provider keys (BYOK)" result={loaderData.byok}>
        {(byok) =>
          byok.keys.length === 0 ? (
            <p className="muted">No provider keys attached.</p>
          ) : (
            <>
              {byok.total > byok.keys.length && (
                <p className="muted">
                  Showing {byok.keys.length} of {byok.total}.
                </p>
              )}
              <div className="table-scroll">
                <table>
                  <thead>
                    <tr>
                      <th>Provider</th>
                      <th>Name</th>
                      <th>Key</th>
                      <th>Status</th>
                      <th>Attached</th>
                    </tr>
                  </thead>
                  <tbody>
                    {byok.keys.map((key, index) => (
                      <tr key={index}>
                        <td>{key.provider}</td>
                        <td>{key.name ?? <span className="muted">–</span>}</td>
                        <td>
                          <code>{key.label}</code>
                        </td>
                        <td>{key.disabled ? <span className="tag">disabled</span> : "active"}</td>
                        <td>{formatDateTime(key.created_at)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </>
          )
        }
      </Section>
    </div>
  );
}

function Fact({ label, value, strong }: { label: string; value: string; strong?: boolean }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd className={strong ? "strong" : undefined}>{value}</dd>
    </div>
  );
}

function BudgetTable({ budgets, blocking }: { budgets: Budget[]; blocking: Budget | null }) {
  return (
    <div className="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Scope</th>
            <th className="num">Limit</th>
            <th className="num">Spent</th>
            <th className="num">Remaining</th>
            <th>Resets</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {budgets.map((budget, index) => (
            <tr key={index}>
              <td>
                {budget.scope}
                {budget.includes_byok && <small className="muted"> counts BYOK</small>}
              </td>
              <td className="num">{formatUsd(budget.limit)}</td>
              <td className="num">{formatUsd(budget.spent)}</td>
              <td className="num">{formatUsd(budget.remaining)}</td>
              <td>{budget.reset ? `${budget.reset}, next ${formatDateTime(budget.resets_at)}` : "never"}</td>
              <td>{blocking !== null && sameBudget(budget, blocking) && <span className="tag">blocks first</span>}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** The effective budget is one of the listed ones; OpenRouter gives no ID, so match on content. */
function sameBudget(a: Budget, b: Budget): boolean {
  return (
    a.scope === b.scope &&
    a.limit === b.limit &&
    a.spent === b.spent &&
    a.resets_at === b.resets_at &&
    a.includes_byok === b.includes_byok
  );
}
