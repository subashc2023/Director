import type { ApiErrorBody } from "./bindings/ApiErrorBody";

const TIMEOUT_MS = 10_000;

/** The daemon answered with a non-2xx status. */
export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/**
 * Calls the daemon's JSON API at `/api${path}` and resolves with the parsed body. `/api` is
 * always same-origin: the daemon serves this UI, or Vite proxies to it, and the login cookie
 * rides along.
 * Throws ApiError for a non-2xx response, and Error when the daemon is unreachable or takes
 * longer than 10 s. A 401 (no valid login) also sends the page to /signin; the `/auth/*` calls
 * are exempt, since there a 401 means "wrong email or password".
 */
export async function api<T>(path: string, init: RequestInit = {}): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`/api${path}`, {
      ...init,
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (cause) {
    const why = cause instanceof Error ? cause.message : String(cause);
    throw new Error(`Can't reach directord at ${window.location.origin}: ${why}`, { cause });
  }
  if (res.status === 401 && !path.startsWith("/auth/")) goToSignIn();
  if (!res.ok) throw new ApiError(res.status, await errorMessage(res));
  // A response without a body (a 204, or a 202 such as an allowed tool call's) is called as
  // api<void>(...).
  if (res.status === 204 || res.headers.get("content-length") === "0") return undefined as T;
  // Unchecked: T comes from bindings/, generated from the daemon's own Rust types.
  return (await res.json()) as T;
}

/** POST/PATCH helper: a JSON body with the content type the daemon requires. */
export function json(method: "POST" | "PUT" | "PATCH" | "DELETE", body: unknown): RequestInit {
  return { method, headers: { "content-type": "application/json" }, body: JSON.stringify(body) };
}

/**
 * A full navigation, not a router one: it works from loaders and event handlers alike, and
 * drops every bit of signed-in state in memory. The caller still throws its ApiError; the page
 * is on its way out.
 */
function goToSignIn() {
  const { pathname, search } = window.location;
  if (pathname === "/signin" || pathname === "/setup") return;
  window.location.assign(`/signin?next=${encodeURIComponent(pathname + search)}`);
}

async function errorMessage(res: Response): Promise<string> {
  const text = await res.text();
  try {
    const body: unknown = JSON.parse(text);
    if (isApiErrorBody(body)) return body.error;
  } catch {
    // Not JSON: axum's own rejections (e.g. a malformed request body) are plain text.
  }
  return text || `${res.status} ${res.statusText}`;
}

function isApiErrorBody(value: unknown): value is ApiErrorBody {
  return (
    typeof value === "object" &&
    value !== null &&
    "error" in value &&
    typeof value.error === "string"
  );
}
