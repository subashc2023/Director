import type { ReactNode } from "react";
import {
  isRouteErrorResponse,
  Links,
  Meta,
  NavLink,
  Outlet,
  Scripts,
  ScrollRestoration,
} from "react-router";
import type { Route } from "./+types/root";
import "./app.css";

export function Layout({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>Director</title>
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
    <div className="shell">
      <nav>
        <strong>Director</strong>
        <NavLink to="/chat">Chat</NavLink>
        <NavLink to="/" end>
          Overview
        </NavLink>
        <NavLink to="/projects">Projects</NavLink>
        <NavLink to="/supply">Supply</NavLink>
      </nav>
      <main>
        <Outlet />
      </main>
    </div>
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
