import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { isRouteErrorResponse, useRevalidator } from "react-router";
import { api, json } from "./api";

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** A route's own error screen, so the shell stays when only this page's call failed. */
export function RouteError({ title, error }: { title: string; error: unknown }) {
  const { revalidate, state } = useRevalidator();
  const message = isRouteErrorResponse(error) ? `${error.status} ${error.statusText}` : errorText(error);
  return (
    <>
      <h2>{title}</h2>
      <p role="alert" className="error">
        {message}
      </p>
      <button type="button" onClick={() => void revalidate()} disabled={state !== "idle"}>
        Retry
      </button>
    </>
  );
}

/** A call made for the shell: in flight, answered, or failed with a message to show. */
export type Loadable<T> =
  | { status: "loading" }
  | { status: "ready"; data: T }
  | { status: "error"; message: string };

export const LOADING = { status: "loading" } as const;

/**
 * GET `path` when the component mounts, when `path` or `key` change, and when the returned
 * function is called. Each answer replaces the last; a reload keeps showing the old one until
 * the new one arrives, so a refresh doesn't flash. `path` null makes no call.
 */
export function useLoad<T>(path: string | null, key = ""): [Loadable<T>, () => void] {
  const [result, setResult] = useState<{ path: string; value: Loadable<T> } | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (path === null) return;
    let cancelled = false;
    api<T>(path).then(
      (data) => {
        if (!cancelled) setResult({ path, value: { status: "ready", data } });
      },
      (cause: unknown) => {
        if (!cancelled) setResult({ path, value: { status: "error", message: errorText(cause) } });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [path, key, tick]);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  return [result !== null && result.path === path ? result.value : LOADING, reload];
}

/**
 * Where a saved value lives: `read` takes it from the `GET` body, `write` makes the `PUT` body.
 * Define it outside the component, so the hook sees the same one on every render.
 */
export interface SavedSpec<Body, T> {
  path: string;
  read: (body: Body) => T;
  write: (value: T) => unknown;
}

/**
 * A value the account saves whole (`GET`, then `PUT` on each change). `save` shows the new value
 * at once and sends it, saves going out in order; one the daemon refuses sets `error`, and the
 * value goes back to what the daemon has. Until the first read, `value` is loading.
 */
export function useSaved<Body, T>(spec: SavedSpec<Body, T>) {
  const [loaded, reload] = useLoad<Body>(spec.path);
  const [saved, setSaved] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const queue = useRef(Promise.resolve());
  const save = useCallback(
    (value: T) => {
      setSaved(value);
      setError(null);
      queue.current = queue.current.then(async () => {
        try {
          await api<unknown>(spec.path, json("PUT", spec.write(value)));
        } catch (cause) {
          setError(errorText(cause));
          setSaved(null);
          reload();
        }
      });
    },
    [spec, reload],
  );
  return useMemo(() => {
    const value: Loadable<T> =
      saved !== null
        ? { status: "ready", data: saved }
        : loaded.status === "ready"
          ? { status: "ready", data: spec.read(loaded.data) }
          : loaded;
    return { value, save, error, reload };
  }, [saved, loaded, save, error, reload, spec]);
}

/**
 * A call's pending flag and last error, for the buttons that make one. `run` resolves to whether
 * the call worked; `onDone` runs after each one that did.
 */
export function useAction(onDone?: () => void) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run(call: () => Promise<unknown>): Promise<boolean> {
    setPending(true);
    setError(null);
    try {
      await call();
      onDone?.();
      return true;
    } catch (cause) {
      setError(errorText(cause));
      return false;
    } finally {
      setPending(false);
    }
  }
  return { pending, error, run };
}

/**
 * The loading line, or the error with a Retry, of a call (`what`: "the models"); nothing once the
 * call has answered.
 */
export function Loaded({ state, what, retry }: { state: Loadable<unknown>; what: string; retry: () => void }) {
  if (state.status === "loading") return <p className="muted">Loading…</p>;
  if (state.status !== "error") return null;
  return (
    <div>
      <p role="alert" className="error">
        Couldn't load {what}: {state.message}
      </p>
      <button type="button" onClick={retry}>
        Retry
      </button>
    </div>
  );
}
