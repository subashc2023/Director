import type { ApiErrorBody } from "./bindings/ApiErrorBody";

const TIMEOUT_MS = 10_000;

/**
 * Base URL of directord for this page. The packaged desktop app loads its pages from a Tauri
 * origin (tauri://localhost, or http://tauri.localhost on Windows), so it calls the daemon by
 * URL; keep that URL in sync with connect-src in apps/desktop/src-tauri/tauri.conf.json.
 * Everywhere else it's "" (same origin): the daemon serves this UI, or Vite proxies /api to it.
 */
function directorUrl(): string {
  const { hostname, protocol } = window.location;
  return protocol === "tauri:" || hostname === "tauri.localhost" ? "http://127.0.0.1:7777" : "";
}

/** The daemon answered with a non-2xx status. */
export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/**
 * Calls the daemon's JSON API at `/api${path}` and resolves with the parsed body.
 * Throws ApiError for a non-2xx response, and Error when the daemon is unreachable or takes
 * longer than 10 s.
 */
export async function api<T>(path: string, init: RequestInit = {}): Promise<T> {
  const base = directorUrl();
  let res: Response;
  try {
    res = await fetch(`${base}/api${path}`, {
      ...init,
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (cause) {
    const where = base || window.location.origin;
    const why = cause instanceof Error ? cause.message : String(cause);
    throw new Error(`Can't reach directord at ${where}: ${why}`, { cause });
  }
  if (!res.ok) throw new ApiError(res.status, await errorMessage(res));
  // A 204 has no body; call it as api<void>(...).
  if (res.status === 204) return undefined as T;
  // Unchecked: T comes from bindings/, generated from the daemon's own Rust types.
  return (await res.json()) as T;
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
