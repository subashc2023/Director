import { useId, useState } from "react";
import { api, json } from "./api";
import type { Pool } from "./bindings/Pool";
import type { PoolAdd } from "./bindings/PoolAdd";
import type { PoolUpdate } from "./bindings/PoolUpdate";
import type { UsdNanos } from "./bindings/UsdNanos";
import { Loaded, useAction, useLoad } from "./load";
import { formatUsd } from "./money";
import { dollarsText, parseDollars } from "./schedule-form";
import type { UsableTeam } from "./teams";
import { KeyBalances } from "./key-balances";

/**
 * Settings → Usage, Pool: the money each team you manage puts in for its paid calls
 * (`GET /api/teams/:id/pool`). What is left, this hour against its most, Go on once the hour is
 * spent, and forms to add money, set the most an hour and the top-up: weekly, or whenever it runs
 * low within a most a month. Then its keys' balances (`KeyBalances`).
 */
export function PoolSection({ teams }: { teams: UsableTeam[] }) {
  return (
    <section>
      <h3>Pool</h3>
      <p className="muted small">Every paid call draws on its team's pool. Your machines' models are free.</p>
      {teams.map((team) => (
        <TeamPool key={team.id} team={team} />
      ))}
    </section>
  );
}

function TeamPool({ team }: { team: UsableTeam }) {
  const [loaded, reload] = useLoad<Pool>(`/teams/${team.id}/pool`);
  const action = useAction(reload);
  const path = `/teams/${team.id}/pool`;
  if (loaded.status !== "ready") return <Loaded what="the pool" state={loaded} retry={reload} />;
  const pool = loaded.data;
  const hourSpent = !pool.go_on && pool.this_hour >= pool.hourly;
  const patch = (body: PoolUpdate) => action.run(() => api<Pool>(path, json("PATCH", body)));
  return (
    <div className="pool">
      <h4>{team.label}</h4>
      <dl className="facts">
        <div>
          <dt>Left</dt>
          <dd>
            {formatUsd(pool.left)} <span className="muted">of {formatUsd(pool.added)}</span>
          </dd>
        </div>
        <div>
          <dt>This hour</dt>
          <dd>
            {formatUsd(pool.this_hour)} <span className="muted">of {formatUsd(pool.hourly)}</span>
            {pool.go_on && <span className="muted"> · going on</span>}
            {hourSpent && (
              <button
                type="button"
                className="link"
                disabled={action.pending}
                onClick={() => void action.run(() => api<Pool>(`${path}/go-on`, json("POST", {})))}
              >
                Go on
              </button>
            )}
          </dd>
        </div>
        {pool.keep_full_most !== null && (
          <div>
            <dt>Topped up</dt>
            <dd>
              {formatUsd(pool.topped_this_month)}{" "}
              <span className="muted">of {formatUsd(pool.keep_full_most)} this month</span>
            </dd>
          </div>
        )}
      </dl>
      <DollarForm
        label="Add"
        button="Add"
        shown={null}
        pending={action.pending}
        save={(amount) => {
          if (amount === null) return;
          const body: PoolAdd = { amount };
          void action.run(() => api<Pool>(path, json("POST", body)));
        }}
      />
      <DollarForm
        label="Most an hour"
        button="Save"
        shown={pool.hourly}
        pending={action.pending}
        save={(hourly) => {
          if (hourly !== null) void patch({ hourly });
        }}
      />
      <DollarForm
        label="Top up to"
        hint={pool.keep_full_most === null ? "Mondays; empty for none" : "Below a fifth; empty for none"}
        button="Save"
        shown={pool.refill_to}
        empty
        pending={action.pending}
        save={(refill) => void patch({ refill_to: refill ?? 0 })}
      />
      <DollarForm
        label="Most a month"
        hint="Keeps it full; empty for weekly"
        button="Save"
        shown={pool.keep_full_most}
        empty
        pending={action.pending}
        save={(most) => void patch({ keep_full_most: most ?? 0 })}
      />
      <KeyBalances team={team.id} />
      {action.error && (
        <p role="alert" className="error small">
          {action.error}
        </p>
      )}
    </div>
  );
}

/**
 * A dollar amount and its button. `shown`: the saved amount the field starts with, if any. With
 * `empty`, a blank field saves `null`.
 */
function DollarForm({
  label,
  hint,
  button,
  shown,
  empty = false,
  pending,
  save,
}: {
  label: string;
  hint?: string;
  button: string;
  shown: UsdNanos | null;
  empty?: boolean;
  pending: boolean;
  save: (amount: UsdNanos | null) => void;
}) {
  const id = useId();
  const [typed, setTyped] = useState<string | null>(null);
  const text = typed ?? (shown === null ? "" : dollarsText(shown));
  const blank = text.trim() === "";
  const amount = blank ? null : parseDollars(text);
  const valid = blank ? empty : amount !== null;
  return (
    <form
      className="budget-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (!valid) return;
        save(amount);
        setTyped(null);
      }}
    >
      <label htmlFor={id}>{label}</label>
      <span className="muted">$</span>
      <input id={id} inputMode="decimal" value={text} onChange={(event) => setTyped(event.target.value)} />
      <button type="submit" disabled={!valid || pending || typed === null}>
        {button}
      </button>
      {hint && <span className="muted small">{hint}</span>}
    </form>
  );
}
