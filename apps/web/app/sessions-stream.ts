import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "./api";
import type { Session } from "./bindings/Session";
import { errorText, LOADING, type Loadable } from "./load";

/**
 * The account's chats, from the session list stream (`GET /api/sessions/events`): the whole list
 * at once, and again whenever it changes, such as an agent's turn starting with nobody on its
 * page. EventSource reconnects by itself after a drop, and after the daemon ends the stream with
 * `renew`, as it does every so often so a sign-out ends it. When the stream is refused (signed
 * out, or a proxy whose daemon is down), a plain read says which (a 401 goes to sign in) and a
 * new stream opens a second later. `refresh` reads the list now, after this tab changed it; its
 * answer is dropped if the stream sent a list after it was asked.
 */
export function useSessions(): [Loadable<Session[]>, () => void] {
  const [sessions, setSessions] = useState<Loadable<Session[]>>(LOADING);
  const [reconnects, setReconnects] = useState(0);
  /** Bumped by each list the stream sends, so an older read can't replace it. */
  const sent = useRef(0);
  useEffect(() => {
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const source = new EventSource("/api/sessions/events");
    source.addEventListener("sessions", (event: MessageEvent<string>) => {
      sent.current += 1;
      setSessions({ status: "ready", data: JSON.parse(event.data) as Session[] });
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED) return;
      api<Session[]>("/sessions")
        .then(
          (data) => {
            if (!cancelled) setSessions({ status: "ready", data });
          },
          (cause: unknown) => {
            if (!cancelled) setSessions({ status: "error", message: errorText(cause) });
          },
        )
        .finally(() => {
          if (!cancelled) retry = setTimeout(() => setReconnects((n) => n + 1), 1000);
        });
    };
    return () => {
      cancelled = true;
      clearTimeout(retry);
      source.close();
    };
  }, [reconnects]);
  const refresh = useCallback(() => {
    const asked = sent.current;
    api<Session[]>("/sessions").then(
      (data) => {
        if (sent.current === asked) setSessions({ status: "ready", data });
      },
      (cause: unknown) => {
        if (sent.current === asked) setSessions({ status: "error", message: errorText(cause) });
      },
    );
  }, []);
  return [sessions, refresh];
}
