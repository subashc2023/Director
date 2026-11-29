import type { ReactNode } from "react";
import { isRouteErrorResponse, Links, Meta, Outlet, Scripts, ScrollRestoration } from "react-router";
import type { Route } from "./+types/root";
import { Dialogs } from "./dialogs";
// Imported for its side effect too: it puts the saved theme on <html> before the first render.
import "./prefs";
import "./app.css";

export function Layout({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        {/* Cover: the page reaches a curved screen's corners, and pads by its safe areas (base.css). */}
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <title>Director</title>
        {/* So Add to Home Screen, and Install, open it in a window of its own. */}
        <link rel="manifest" href="/manifest.webmanifest" />
        <link rel="apple-touch-icon" href="/apple-touch-icon.png" />
        <Meta />
        <Links />
      </head>
      <body>
        {children}
        <ScrollRestoration />
        <Scripts />
      </body>
    </html>
  );
}

export default function App() {
  return (
    <>
      <Outlet />
      <Dialogs />
    </>
  );
}

export function HydrateFallback() {
  return <p className="status">Loading…</p>;
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  const message = isRouteErrorResponse(error)
    ? `${error.status} ${error.statusText}`
    : error instanceof Error
      ? error.message
      : String(error);
  return (
    <main className="status">
      <h1>Something went wrong</h1>
      <p role="alert">{message}</p>
      {/* Usually the daemon wasn't running yet; a reload retries every loader. */}
      <button type="button" onClick={() => window.location.reload()}>
        Retry
      </button>
    </main>
  );
}
