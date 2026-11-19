import type { Session } from "./bindings/Session";

/**
 * How many things wait for you: the asks you hold plus the paused agents. It is the Agents
 * page's "Needs you" (`GET /api/agents`: `agents::held_asks` and the board's `paused` rows),
 * worked out from the session list the app already streams.
 *
 * An ask is yours while no agent holds it (`awaiting_with`). A paused agent counts when no turn
 * runs in it and no ask waits in it, and when the board lists it: a chat with the Director that
 * hired no one is just a chat, so it is left out.
 */
export function needsYou(sessions: Session[]): number {
  const hirers = new Set(sessions.flatMap((session) => (session.parent_id === null ? [] : [session.parent_id])));
  let waiting = 0;
  for (const session of sessions) {
    if (session.awaiting_approval !== null) {
      if (session.awaiting_with === null) waiting += 1;
    } else if (
      session.paused !== null &&
      !session.running &&
      session.role !== null &&
      (session.parent_id !== null || hirers.has(session.id))
    ) {
      waiting += 1;
    }
  }
  return waiting;
}
