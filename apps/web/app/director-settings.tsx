import { useId, useState } from "react";
import { useShell } from "./shell-state";

/**
 * Settings → Director: what every chat with it shares (`/api/director`). Here, the allowance a
 * new chat starts with: what it and its agents may spend per message from you. Its tools are set
 * in any chat's Config → Tools.
 */
export function DirectorSettings() {
  const { director } = useShell();
  /** The dollars being typed; null while the field shows the saved allowance. */
  const [typed, setTyped] = useState<string | null>(null);
  const id = useId();

  const { settings } = director;
  if (settings.status !== "ready") {
    return settings.status === "error" ? (
      <p role="alert" className="error">
        Couldn't load your Director's settings: {settings.message}
      </p>
    ) : (
      <p className="muted">Loading…</p>
    );
  }
  const usd = typed === null ? null : Number(typed);
  const nanos = usd === null || !Number.isFinite(usd) ? null : Math.round(usd * 1e9);
  return (
    <section>
      <h3>Allowance</h3>
      <p className="muted small">What a new chat and its agents may spend per message from you.</p>
      {director.error && (
        <p role="alert" className="error">
          Couldn't save: {director.error}
        </p>
      )}
      <form
        className="budget-form"
        onSubmit={(event) => {
          event.preventDefault();
          if (nanos === null || nanos <= 0) return;
          director.save({ allowance: nanos });
          setTyped(null);
        }}
      >
        <label htmlFor={id}>Dollars</label>
        <input
          id={id}
          type="number"
          min="0.01"
          step="0.01"
          inputMode="decimal"
          value={typed ?? String(settings.data.allowance / 1e9)}
          onChange={(event) => setTyped(event.target.value)}
        />
        {typed !== null && (
          <button type="submit" disabled={nanos === null || nanos <= 0}>
            Save
          </button>
        )}
      </form>
      <h3>Tools</h3>
      <p className="muted small">Set in any chat's Config → Tools, for every chat.</p>
    </section>
  );
}
