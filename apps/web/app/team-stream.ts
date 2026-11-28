import { useEffect, useState } from "react";
import { api } from "./api";
import type { Team } from "./bindings/Team";
import { errorText } from "./load";
import { mergeTeam } from "./team.ts";

/** Which part of a tree's history the team view shows (`Window` in chat/api/team.rs). */
export type TeamWindow = "run" | "all";

/** The team as the page has it, and how far its clock is from the daemon's. */
export interface TeamState {
  team: Team;
  /** Add to `Date.now()` to get the daemon's clock, as of when `team` arrived. */
  skew: number;
}

/**
 * The team of the chat you started, `session`, from the team stream (`GET
 * /api/sessions/:id/team/events`): the whole window at first, then only what is new, which
 * `mergeTeam` appends. EventSource reconnects by itself after a drop and after the daemon's
 * `renew`, and each connection starts with a whole answer, so `fresh` marks it. When the stream is
 * refused (signed out, or a proxy whose daemon is down), a plain read says which (a 401 goes to
 * sign in) and a new stream opens a second later. Nothing opens for `session` null. `error` says
 * why the last read failed; the team shown stays the last one that came.
 */
export function useTeam(session: number | null, window: TeamWindow): [TeamState | null, string | null] {
  const [state, setState] = useState<TeamState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reconnects, setReconnects] = useState(0);
  useEffect(() => {
    if (session === null) return;
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let fresh = true;
    const show = (team: Team, whole: boolean) => {
      setError(null);
      setState((shown) => ({ team: mergeTeam(shown?.team ?? null, team, whole), skew: Date.parse(team.now) - Date.now() }));
    };
    const source = new EventSource(`/api/sessions/${session}/team/events?window=${window}`);
    source.onopen = () => {
      fresh = true;
    };
    source.addEventListener("team", (event: MessageEvent<string>) => {
      const whole = fresh;
      fresh = false;
      show(JSON.parse(event.data) as Team, whole);
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED) return;
      api<Team>(`/sessions/${session}/team?window=${window}`)
        .then(
          (team) => {
            if (!cancelled) show(team, true);
          },
          (cause: unknown) => {
            if (!cancelled) setError(errorText(cause));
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
  }, [session, window, reconnects]);
  // Another tree's team is none, however briefly the page still holds it.
  return [state !== null && state.team.root === session ? state : null, error];
}
