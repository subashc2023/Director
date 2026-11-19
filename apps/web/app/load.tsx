import { useCallback, useEffect, useState } from "react";
import { isRouteErrorResponse, useRevalidator } from "react-router";
import { api } from "./api";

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
