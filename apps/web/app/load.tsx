import { isRouteErrorResponse, useRevalidator } from "react-router";

/** What one section of a page got: its data, or the message to show in its place. */
export type Settled<T> = { ok: true; data: T } | { ok: false; error: string };

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Never rejects, so one failed call can't blank the sections that worked. */
export async function settle<T>(call: Promise<T>): Promise<Settled<T>> {
  try {
    return { ok: true, data: await call };
  } catch (error) {
    return { ok: false, error: errorText(error) };
  }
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
