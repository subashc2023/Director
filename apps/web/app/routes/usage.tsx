import { Link } from "react-router";
import { api } from "../api";
import type { DemandRow } from "../bindings/DemandRow";
import type { Ledger } from "../bindings/Ledger";
import type { SupplyRow } from "../bindings/SupplyRow";
import type { SupplySource } from "../bindings/SupplySource";
import { settle } from "../load";
import { formatUsd } from "../money";
import { Section } from "../usage";
import type { Route } from "./+types/usage";

/**
 * The ledger (`GET /api/ledger`): your chats' model calls over the last 30 days, by the team that
 * paid and where each call went (supply), and by the agent tree or chat that made it (demand).
 * Both tables count the same calls, so their totals match.
 */
export const handle = { title: "Usage" };

export function clientLoader() {
  return { ledger: settle(api<Ledger>("/ledger")) };
}

export default function Usage({ loaderData }: Route.ComponentProps) {
  return (
    <div className="wide">
      <Section title="Ledger" result={loaderData.ledger}>
        {(ledger) =>
          ledger.demand.length === 0 ? (
            <p className="muted">No model calls since {ledger.since} (UTC).</p>
          ) : (
            <>
              <p className="muted">Your chats' model calls since {ledger.since} (UTC).</p>
              <Supply rows={ledger.supply} />
              <Demand rows={ledger.demand} />
            </>
          )
        }
      </Section>
    </div>
  );
}

function sourceLabel(source: SupplySource): string {
  switch (source.kind) {
    case "provider":
      return source.label;
    case "machine":
      return `${source.name} (machine)`;
    case "removed_machine":
      return "Removed machine";
    case "reviews":
      return "Sentinel reviews";
  }
}

function sum<T>(rows: T[], value: (row: T) => number): number {
  return rows.reduce((total, row) => total + value(row), 0);
}

function tokens(count: number | null): string {
  return count === null ? "–" : count.toLocaleString();
}

/** A cost, with how many calls it leaves out for coming without a price. */
function CostCell({ cost, unpriced }: { cost: number; unpriced: number }) {
  return (
    <td className="num">
      {formatUsd(cost)}
      {unpriced > 0 && <small className="muted"> + {unpriced.toLocaleString()} unpriced</small>}
    </td>
  );
}

function Supply({ rows }: { rows: SupplyRow[] }) {
  return (
    <>
      <h3>By supply</h3>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Paid by</th>
              <th>Served by</th>
              <th className="num">Calls</th>
              <th className="num">Prompt tokens</th>
              <th className="num">Reply tokens</th>
              <th className="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row, index) => (
              <tr key={index}>
                <td>{row.team ?? <span className="muted">a deleted team</span>}</td>
                <td>{sourceLabel(row.source)}</td>
                <td className="num">{row.calls.toLocaleString()}</td>
                <td className="num">{tokens(row.prompt_tokens)}</td>
                <td className="num">{tokens(row.completion_tokens)}</td>
                <CostCell cost={row.cost} unpriced={row.unpriced_calls} />
              </tr>
            ))}
          </tbody>
          <tfoot>
            <tr>
              <th scope="row" colSpan={2}>
                Total
              </th>
              <td className="num">{sum(rows, (row) => row.calls).toLocaleString()}</td>
              <td className="num">{tokens(sum(rows, (row) => row.prompt_tokens ?? 0))}</td>
              <td className="num">{tokens(sum(rows, (row) => row.completion_tokens ?? 0))}</td>
              <CostCell cost={sum(rows, (row) => row.cost)} unpriced={sum(rows, (row) => row.unpriced_calls)} />
            </tr>
          </tfoot>
        </table>
      </div>
    </>
  );
}

function Demand({ rows }: { rows: DemandRow[] }) {
  return (
    <>
      <h3>By chat</h3>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Chat</th>
              <th className="num">Calls</th>
              <th className="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.session_id}>
                <td>
                  <Link to={`/chat/${row.session_id}`}>{row.title}</Link>
                  {row.tree && <small className="muted"> and its agents</small>}
                </td>
                <td className="num">{row.calls.toLocaleString()}</td>
                <CostCell cost={row.cost} unpriced={row.unpriced_calls} />
              </tr>
            ))}
          </tbody>
          <tfoot>
            <tr>
              <th scope="row">Total</th>
              <td className="num">{sum(rows, (row) => row.calls).toLocaleString()}</td>
              <CostCell cost={sum(rows, (row) => row.cost)} unpriced={sum(rows, (row) => row.unpriced_calls)} />
            </tr>
          </tfoot>
        </table>
      </div>
    </>
  );
}
