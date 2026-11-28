import { useEffect, useEffectEvent } from "react";

/** How long after a refused stream, and the read that follows it, a new one opens. */
const RECONNECT_MS = 1000;

/** What a stream does with what it's sent. Read when each thing happens, so a new one doesn't reopen it. */
export interface StreamHandlers<R> {
  /** Each named event's data; `close` ends the stream until the URL changes. */
  events: Record<string, (data: string, close: () => void) => void>;
  /** A connection opened: the first, and each the browser makes again by itself. */
  onOpen?: () => void;
  /** The connection dropped, not after a `renew`: the browser is reconnecting by itself. */
  onDrop?: () => void;
  /** Read at each open and added to the URL's query: a position that moves without reopening it. */
  query?: () => string;
  /**
   * The stream was refused (signed out, the thing gone, a proxy whose daemon is down), which the
   * browser doesn't retry: `read` says which (a 401 goes to sign in), and a new stream opens a
   * second later. Without it, a refused stream stays closed. Answers after the URL changed are
   * dropped.
   */
  refused?: {
    read: () => Promise<R>;
    onRead: (value: R) => void;
    onFailed: (cause: unknown) => void;
  };
}

/**
 * Follows the daemon's server-sent events at `url`; null opens nothing. A new URL closes the
 * stream and opens another. The daemon ends each stream after a while with a `renew` event, and
 * the browser reconnects by itself, as after a drop; `onDrop` hears only the drops that aren't a
 * renew's.
 */
export function useEventSource<R = never>(url: string | null, handlers: StreamHandlers<R>) {
  const current = useEffectEvent(() => handlers);
  useEffect(() => {
    if (url === null) return;
    let ended = false;
    let source: EventSource | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const open = () => {
      const query = current().query?.();
      const stream = new EventSource(query === undefined ? url : `${url}${url.includes("?") ? "&" : "?"}${query}`);
      source = stream;
      const close = () => stream.close();
      let renewing = false;
      stream.onopen = () => current().onOpen?.();
      stream.addEventListener("renew", () => {
        renewing = true;
      });
      for (const type of Object.keys(current().events)) {
        stream.addEventListener(type, (event: MessageEvent<string>) => current().events[type]?.(event.data, close));
      }
      stream.onerror = () => {
        if (stream.readyState !== EventSource.CLOSED) {
          if (!renewing) current().onDrop?.();
          renewing = false;
          return;
        }
        const refused = current().refused;
        if (refused === undefined) return;
        refused
          .read()
          .then(
            (value) => {
              if (!ended) current().refused?.onRead(value);
            },
            (cause: unknown) => {
              if (!ended) current().refused?.onFailed(cause);
            },
          )
          .finally(() => {
            if (!ended) retry = setTimeout(open, RECONNECT_MS);
          });
      };
    };
    open();
    return () => {
      ended = true;
      clearTimeout(retry);
      source?.close();
    };
  }, [url]);
}
