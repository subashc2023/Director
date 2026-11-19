import type { ApiErrorBody } from "./bindings/ApiErrorBody";

/**
 * Longer than the daemon's own longest wait on someone else (a provider's model list, 20 s, then
 * OpenRouter's prices, 20 s), so a slow machine or provider shows the daemon's own error rather
 * than this one. Only a daemon that took the request and hung waits this long; one that is down
 * fails at once.
 */
const TIMEOUT_MS = 45_000;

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
 * Throws ApiError for a non-2xx response, and Error (`noResponse`) when the daemon is unreachable
 * or takes longer than `timeoutMs`: `TIMEOUT_MS` but for a call the daemon answers only once a
 * machine has done something long (an update). A 401 (no valid login) also sends the page to
 * /signin; the `/auth/*` calls are exempt, since there a 401 means "wrong email or password".
 */
export async function api<T>(
  path: string,
  init: RequestInit = {},
  timeoutMs: number = TIMEOUT_MS,
): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`/api${path}`, {
      ...init,
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (cause) {
    throw noResponse(cause, window.location.origin, timeoutMs);
  }
  if (res.status === 401 && !path.startsWith("/auth/")) goToSignIn();
  if (!res.ok) throw new ApiError(res.status, await errorMessage(res));
  // A response without a body (a 204, or a 202 such as an allowed tool call's) is called as
  // api<void>(...).
  if (res.status === 204 || res.headers.get("content-length") === "0") return undefined as T;
  // Unchecked: T comes from bindings/, generated from the daemon's own Rust types.
  return (await res.json()) as T;
}

/**
 * What a request that got no response says: the daemon at `origin` took longer than `timeoutMs`,
 * which is not the same as being out of reach.
 */
export function noResponse(cause: unknown, origin: string, timeoutMs: number = TIMEOUT_MS): Error {
  if (cause instanceof DOMException && cause.name === "TimeoutError") {
    return new Error(`directord didn't answer within ${timeoutMs / 1000} seconds`, { cause });
  }
  const why = cause instanceof Error ? cause.message : String(cause);
  return new Error(`Can't reach directord at ${origin}: ${why}`, { cause });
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
