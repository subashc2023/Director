import { isRouteErrorResponse, useRevalidator } from "react-router";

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
