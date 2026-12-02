import { useCallback, useRef, useState } from "react";
import { api } from "./api";
import type { Session } from "./bindings/Session";
import { useEventSource } from "./event-source";
import { errorText, LOADING, type Loadable } from "./load";

/**
 * The account's chats, from the session list stream (`GET /api/sessions/events`): the whole list
 * at once, and again whenever it changes, such as an agent's turn starting with nobody on its
 * page; and the chats shared with it (`shared`), the same way. EventSource reconnects by itself
 * after a drop, and after the daemon ends the stream with `renew`, as it does every so often so a
 * sign-out ends it. When the stream is refused (signed out, or a proxy whose daemon is down), a
 * plain read says which (a 401 goes to sign in) and a new stream opens a second later. `refresh`
 * reads the list now, after this tab changed it; its answer is dropped if the stream sent a list
 * after it was asked.
 */
export function useSessions(): [Loadable<Session[]>, () => void, Loadable<Session[]>] {
  const [sessions, setSessions] = useState<Loadable<Session[]>>(LOADING);
  const [shared, setShared] = useState<Loadable<Session[]>>(LOADING);
  /** Bumped by each list the stream sends, so an older read can't replace it. */
  const sent = useRef(0);
  useEventSource("/api/sessions/events", {
    events: {
      sessions: (data) => {
        sent.current += 1;
        setSessions({ status: "ready", data: JSON.parse(data) as Session[] });
      },
      shared: (data) => setShared({ status: "ready", data: JSON.parse(data) as Session[] }),
    },
    refused: {
      read: () => Promise.all([api<Session[]>("/sessions"), api<Session[]>("/sessions/shared")]),
      onRead: ([data, shared]) => {
        setSessions({ status: "ready", data });
        setShared({ status: "ready", data: shared });
      },
      onFailed: (cause) => {
        setSessions({ status: "error", message: errorText(cause) });
        setShared({ status: "error", message: errorText(cause) });
      },
    },
  });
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
  return [sessions, refresh, shared];
}
