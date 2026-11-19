import type { Loadable } from "./shell-state";

/** A loading line, or an error with a Retry, for a call the panel depends on. */
export function Pending({ what, state, retry }: { what: string; state: Loadable<unknown>; retry?: () => void }) {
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
