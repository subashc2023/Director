import { useEffect, useEffectEvent, useState } from "react";
import { api } from "./api";
import type { LiveUpdate } from "./bindings/LiveUpdate";
import type { SessionState } from "./bindings/SessionState";
import type { LiveCall } from "./entry-view";
import { errorText } from "./load";

/** How long after a refused events stream a new one opens, while the turn runs. */
const RECONNECT_MS = 1000;

/** An events stream event's data. Unchecked, as in `api`: T comes from bindings/. */
function parsed<T>(event: MessageEvent<string>): T {
  return JSON.parse(event.data) as T;
}

/**
 * While a turn of session `sessionId` runs, follows its events: a `state` whenever the session
 * changes (its new entries, the queue, the title), given to `onState`, and a `live` update as the
 * call in flight streams, kept as `live`. The daemon sends a stored reply's entry before the next
 * call replaces its live copy. The stream ends with the turn (a state that isn't running), and
 * EventSource reconnects by itself from the newest entry it was sent, as it does after a `renew`:
 * the daemon ends every stream after a while, so a sign-out ends it. A stream opens from `after`,
 * the newest entry the page has. `streamError` says why the stream is down, while it is.
 */
export function useSessionEvents({
  sessionId,
  running,
  after,
  onState,
}: {
  sessionId: number | null;
  running: boolean;
  after: number;
  onState: (state: SessionState) => void;
}): { live: LiveCall | null; streamError: string | null } {
  const [live, setLive] = useState<LiveCall | null>(null);
  const [streamError, setStreamError] = useState<string | null>(null);
  /** Counts the events streams opened again after one was refused, to open the next. */
  const [reconnects, setReconnects] = useState(0);
  // Read when a stream opens or a read is made, not a reason to open another.
  const newest = useEffectEvent(() => after);
  const applyState = useEffectEvent(onState);

  useEffect(() => {
    if (!running || sessionId === null) {
      setLive(null);
      return;
    }
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let current: LiveCall | null = null;
    let renewing = false;
    const source = new EventSource(`/api/sessions/${sessionId}/events?after=${newest()}`);
    source.addEventListener("renew", () => {
      renewing = true;
    });
    const apply = (state: SessionState) => {
      setStreamError(null);
      if (!state.session.running) source.close();
      applyState(state);
    };
    source.addEventListener("state", (event: MessageEvent<string>) => apply(parsed<SessionState>(event)));
    source.addEventListener("live", (event: MessageEvent<string>) => {
      const update = parsed<LiveUpdate>(event);
      const before = update.reset || current === null ? { thinking: "", text: "" } : current;
      current = {
        call: update.call,
        thinking: before.thinking + update.thinking,
        text: before.text + update.text,
        entry: update.entry,
        waiting: update.waiting,
      };
      setLive(current);
      setStreamError(null);
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED) {
        if (!renewing) setStreamError("the connection dropped");
        renewing = false;
        return;
      }
      // Refused rather than dropped: signed out, the session gone, or a proxy whose daemon is
      // down, none of which EventSource retries. A plain request says which (a 401 goes to sign
      // in), and a new stream follows a second later while the turn still runs.
      api<SessionState>(`/sessions/${sessionId}?after=${newest()}`)
        .then(
          (state) => {
            if (!cancelled) apply(state);
          },
          (cause: unknown) => {
            if (!cancelled) setStreamError(errorText(cause));
          },
        )
        .finally(() => {
          if (!cancelled) retry = setTimeout(() => setReconnects((n) => n + 1), RECONNECT_MS);
        });
    };
    return () => {
      cancelled = true;
      clearTimeout(retry);
      source.close();
    };
  }, [running, sessionId, reconnects]);

  return { live, streamError };
}
