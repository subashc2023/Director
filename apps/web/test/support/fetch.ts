import { vi } from "vitest";

/** What a stubbed daemon answers for `path`, the part after `/api` (query included). */
export type Answer = (path: string, init?: RequestInit) => Response | Promise<Response>;

/** Puts `answer` in place of `fetch`; the returned mock lists each call's path. */
export function stubFetch(answer: Answer) {
  const fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) =>
    answer(String(input).replace(/^\/api/, ""), init),
  );
  vi.stubGlobal("fetch", fetch);
  return {
    fetch,
    /** The paths asked for, in order. */
    paths: () => fetch.mock.calls.map(([input]) => String(input).replace(/^\/api/, "")),
  };
}

/**
 * A response with the parts `api()` reads. Not a real Response, whose body is a stream: reading
 * this one takes only promises, so `settle()` is sure to see it read.
 */
function respond(status: number, body: unknown): Response {
  const text = JSON.stringify(body);
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: "",
    headers: new Headers({ "content-type": "application/json" }),
    json: async () => JSON.parse(text),
    text: async () => text,
  } as Response;
}

export function ok(body: unknown): Response {
  return respond(200, body);
}

/** The daemon's error body, as `api()` reads it. */
export function failed(status: number, error: string): Response {
  return respond(status, { error });
}

/** A promise the test settles later. */
export function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}
