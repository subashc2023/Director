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
  const hirers = hirersOf(sessions);
  return sessions.filter((session) => waitsForYou(session, hirers)).length;
}

/** The ids of the chats that hired someone. */
export function hirersOf(sessions: readonly Session[]): Set<number> {
  return new Set(sessions.flatMap((session) => (session.parent_id === null ? [] : [session.parent_id])));
}

/** Whether `session` counts in `needsYou`: `hirers` is `hirersOf` the account's sessions. */
export function waitsForYou(session: Session, hirers: ReadonlySet<number>): boolean {
  if (session.awaiting_approval !== null) return session.awaiting_with === null;
  return (
    session.paused !== null &&
    !session.running &&
    session.role !== null &&
    (session.parent_id !== null || hirers.has(session.id))
  );
}
