import { useId, useState } from "react";
import { api, json } from "./api";
import type { DirectorSettings as Settings } from "./bindings/DirectorSettings";
import type { DirectorUpdate } from "./bindings/DirectorUpdate";
import { errorText } from "./load";
import { useLoad } from "./shell-state";

/**
 * Settings → Director: what every chat with it shares (`/director`). For now, the allowance a new
 * chat starts with: what it and its agents may spend per message from you.
 */
export function DirectorSettings() {
  const [loaded, reload] = useLoad<Settings>("/director");
  const [saved, setSaved] = useState<Settings | null>(null);
  /** The dollars being typed; null while the field shows the saved allowance. */
  const [typed, setTyped] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const id = useId();

  const settings = saved ?? (loaded.status === "ready" ? loaded.data : null);
  if (settings === null) {
    return loaded.status === "error" ? (
      <p role="alert" className="error">
        Couldn't load your Director's settings: {loaded.message}
      </p>
    ) : (
      <p className="muted">Loading…</p>
    );
  }
  const usd = typed === null ? null : Number(typed);
  const nanos = usd === null || !Number.isFinite(usd) ? null : Math.round(usd * 1e9);
  const save = async () => {
    if (nanos === null || nanos <= 0) return;
    setError(null);
    try {
      const update: DirectorUpdate = { allowance: nanos };
      setSaved(await api<Settings>("/director", json("PATCH", update)));
      setTyped(null);
    } catch (cause) {
      setError(errorText(cause));
      reload();
    }
  };
  return (
    <section>
      <h3>Allowance</h3>
      <p className="muted small">What a new chat and its agents may spend per message from you.</p>
      {error && (
        <p role="alert" className="error">
          Couldn't save: {error}
        </p>
      )}
      <form
        className="budget-form"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <label htmlFor={id}>Dollars</label>
        <input
          id={id}
          type="number"
          min="0.01"
          step="0.01"
          inputMode="decimal"
          value={typed ?? String(settings.allowance / 1e9)}
          onChange={(event) => setTyped(event.target.value)}
        />
        {typed !== null && (
          <button type="submit" disabled={nanos === null || nanos <= 0}>
            Save
          </button>
        )}
      </form>
    </section>
  );
}
