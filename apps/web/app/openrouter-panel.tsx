import type { ReactNode } from "react";
import type { Balance } from "./bindings/Balance";
import type { Budget } from "./bindings/Budget";
import type { KeyStatus } from "./bindings/KeyStatus";
import { formatUsd } from "./money";
import { useLoad, type Loadable } from "./shell-state";
import { formatDateTime, SpendCells } from "./usage";

/**
 * What OpenRouter lets `team` spend with its keys, read live: the credit balance and this key's
 * spend, limit and budgets. Each part is its own call and shows its own error, e.g. "Set
 * OPENROUTER_MANAGEMENT_KEY and restart directord", with a Retry.
 */
export function OpenRouterPanel({ team }: { team: number }) {
  const [balance, reloadBalance] = useLoad<Balance>(`/openrouter/balance?team=${team}`);
  const [key, reloadKey] = useLoad<KeyStatus>(`/openrouter/key?team=${team}`);
  return (
    <div className="stack">
      <Part title="Balance" result={balance} reload={reloadBalance}>
        {(data) => (
          <dl className="facts">
            <Fact label="Remaining" value={formatUsd(data.remaining)} strong />
            <Fact label="Purchased" value={formatUsd(data.purchased)} />
            <Fact label="Used" value={formatUsd(data.used)} />
          </dl>
        )}
      </Part>
      <Part title="This key" result={key} reload={reloadKey}>
        {(data) => (
          <>
            <p>
              <code>{data.label}</code>
              {data.is_free_tier && <span className="tag">free tier</span>}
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
                    <SpendCells spend={data.spend} />
                  </tr>
                  <tr>
                    <th scope="row">Your own provider keys (BYOK)</th>
                    <SpendCells spend={data.byok_spend} />
                  </tr>
                </tbody>
              </table>
            </div>
            <dl className="facts">
              <Fact
                label="Key limit"
                value={
                  data.limit === null
                    ? "none"
                    : `${formatUsd(data.limit.remaining)} left of ${formatUsd(data.limit.limit)}` +
                      (data.limit.reset ? `, resets ${data.limit.reset}` : "") +
                      (data.limit.includes_byok ? ", counts BYOK" : "")
                }
              />
              <Fact
                label="Free-model requests today"
                value={`${data.free_model_requests_today.used} of ${data.free_model_requests_today.limit}`}
              />
            </dl>
            <p>
              <strong>Budgets</strong>
            </p>
            {data.budgets.length === 0 ? (
              <p className="muted small">Nothing is budgeted.</p>
            ) : (
              <>
                <p className="muted small">In the order OpenRouter enforces them.</p>
                <BudgetTable budgets={data.budgets} blocking={data.effective_budget} />
              </>
            )}
          </>
        )}
      </Part>
    </div>
  );
}

/** One live part of the panel: its heading, then its data, or its error with a Retry. */
function Part<T>({
  title,
  result,
  reload,
  children,
}: {
  title: string;
  result: Loadable<T>;
  reload: () => void;
  children: (data: T) => ReactNode;
}) {
  return (
    <div>
      <p>
        <strong>{title}</strong>
      </p>
      {result.status === "loading" && <p className="muted">Loading…</p>}
      {result.status === "error" && (
        <div className="row">
          <p role="alert" className="error">
            {result.message}
          </p>
          <button type="button" onClick={reload}>
            Retry
          </button>
        </div>
      )}
      {result.status === "ready" && children(result.data)}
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
