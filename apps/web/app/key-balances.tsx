import { useId, useState } from "react";
import { api, json } from "./api";
import type { KeyBalance } from "./bindings/KeyBalance";
import type { KeyBalanceInput } from "./bindings/KeyBalanceInput";
import { Loaded, useAction, useLoad } from "./load";
import { formatUsd } from "./money";
import { parseDollars } from "./schedule-form";

/** The providers a team's key pays for, which can have a balance. */
const PROVIDERS: [string, string][] = [
  ["anthropic", "Anthropic"],
  ["openrouter", "OpenRouter"],
  ["openai", "OpenAI"],
];

const label = (provider: string) => PROVIDERS.find(([id]) => id === provider)?.[1] ?? provider;

/** "Jan 31" for `2027-01-31`, the day as written, whatever the time zone. */
function day(date: string): string {
  return new Date(`${date}T00:00:00Z`).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    timeZone: "UTC",
  });
}

/** A key's line: what it has left, about so when it's Director's own count, its expiry and pace. */
export function keyLine(key: KeyBalance): string {
  const about = key.read_from === "user" ? "about " : "";
  const parts = [`${label(key.provider)}: ${about}${formatUsd(key.left)} left`];
  if (key.expires_on !== null) parts.push(`expires ${day(key.expires_on)}`);
  const unused = key.pace?.unused;
  if (unused != null) parts.push(`about ${formatUsd(unused)} unused at this pace`);
  return parts.join(" · ");
}

/**
 * A team's keys' balances under its pool (`GET /api/teams/:id/pool/keys`): what each paid key
 * has left, read from OpenRouter or entered here from the provider's console, and a form to
 * enter one.
 */
export function KeyBalances({ team }: { team: number }) {
  const path = `/teams/${team}/pool/keys`;
  const [loaded, reload] = useLoad<KeyBalance[]>(path);
  const action = useAction(reload);
  if (loaded.status !== "ready") return <Loaded what="the keys" state={loaded} retry={reload} />;
  return (
    <div className="key-balances">
      <h5>Keys</h5>
      {loaded.data.length === 0 ? (
        <p className="muted small">No balances yet.</p>
      ) : (
        <ul>
          {loaded.data.map((key) => (
            <li key={key.provider}>
              {keyLine(key)}{" "}
              <button
                type="button"
                className="link"
                disabled={action.pending}
                onClick={() => void action.run(() => api(`${path}/${key.provider}`, { method: "DELETE" }))}
              >
                Forget
              </button>
            </li>
          ))}
        </ul>
      )}
      <KeyForm
        pending={action.pending}
        save={(provider, body) => void action.run(() => api(`${path}/${provider}`, json("PUT", body)))}
      />
      {action.error && (
        <p role="alert" className="error small">
          {action.error}
        </p>
      )}
    </div>
  );
}

function KeyForm({ pending, save }: { pending: boolean; save: (provider: string, body: KeyBalanceInput) => void }) {
  const id = useId();
  const [provider, setProvider] = useState("anthropic");
  const [balance, setBalance] = useState("");
  const [expires, setExpires] = useState("");
  const amount = parseDollars(balance);
  return (
    <form
      className="budget-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (amount === null) return;
        save(provider, expires === "" ? { balance: amount } : { balance: amount, expires_on: expires });
        setBalance("");
        setExpires("");
      }}
    >
      <label htmlFor={`${id}-provider`}>Key</label>
      <select id={`${id}-provider`} value={provider} onChange={(event) => setProvider(event.target.value)}>
        {PROVIDERS.map(([value, name]) => (
          <option key={value} value={value}>
            {name}
          </option>
        ))}
      </select>
      <label htmlFor={`${id}-balance`}>Has</label>
      <span className="muted">$</span>
      <input
        id={`${id}-balance`}
        inputMode="decimal"
        value={balance}
        onChange={(event) => setBalance(event.target.value)}
      />
      <label htmlFor={`${id}-expires`}>Expires</label>
      <input id={`${id}-expires`} type="date" value={expires} onChange={(event) => setExpires(event.target.value)} />
      <button type="submit" disabled={amount === null || pending}>
        Save
      </button>
    </form>
  );
}
