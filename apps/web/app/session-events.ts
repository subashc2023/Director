import { useEffect, useRef, useState } from "react";
import { api } from "./api";
import type { LiveUpdate } from "./bindings/LiveUpdate";
import type { SessionState } from "./bindings/SessionState";
import type { LiveCall } from "./entry-view";
import { useEventSource } from "./event-source";
import { errorText } from "./load";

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
  /** The call streaming in, built up from its `live` updates. */
  const building = useRef<LiveCall | null>(null);
  const url = running && sessionId !== null ? `/api/sessions/${sessionId}/events` : null;
  useEffect(() => {
    building.current = null;
    if (url === null) setLive(null);
  }, [url]);

  const apply = (state: SessionState, close?: () => void) => {
    setStreamError(null);
    if (!state.session.running) close?.();
    onState(state);
  };
  useEventSource<SessionState>(url, {
    query: () => `after=${after}`,
    events: {
      state: (data, close) => apply(JSON.parse(data) as SessionState, close),
      live: (data) => {
        const update = JSON.parse(data) as LiveUpdate;
        const before = update.reset || building.current === null ? { thinking: "", text: "" } : building.current;
        building.current = {
          call: update.call,
          thinking: before.thinking + update.thinking,
          text: before.text + update.text,
          entry: update.entry,
          waiting: update.waiting,
        };
        setLive(building.current);
        setStreamError(null);
      },
    },
    onDrop: () => setStreamError("the connection dropped"),
    refused: {
      read: () => api<SessionState>(`/sessions/${sessionId}?after=${after}`),
      onRead: (state) => apply(state),
      onFailed: (cause) => setStreamError(errorText(cause)),
    },
  });

  return { live, streamError };
}
