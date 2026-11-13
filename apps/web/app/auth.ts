import { ApiError } from "./api";

/** Mirrors the daemon's password limits (decision 2 of plans/workspace.md). */
export const PASSWORD = { min: 15, max: 256 } as const;

/** Where to go after signing in: the page that sent you, if it is a path on this site. */
export function safeNext(next: string | null): string {
  if (next === null || !next.startsWith("/") || next.startsWith("//") || next.startsWith("/\\")) {
    return "/chat";
  }
  return next === "/signin" || next === "/setup" ? "/chat" : next;
}

export function formText(form: FormData, name: string): string {
  const value = form.get(name);
  return typeof value === "string" ? value : "";
}

/**
 * The message to show beside a form when the daemon refused what was typed (a 4xx). Anything
 * else, such as an unreachable daemon or a 5xx, is rethrown to the route's error boundary.
 */
export function refusal(cause: unknown): string {
  if (cause instanceof ApiError && cause.status >= 400 && cause.status < 500) return cause.message;
  throw cause;
}
