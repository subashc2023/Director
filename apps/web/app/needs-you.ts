import type { Session } from "./bindings/Session";

/**
 * How many things wait for you: the asks you hold plus the paused agents. It is the Agents
 * page's "Needs you" (`GET /api/agents`: `agents::held_asks` and the board's `paused` rows),
 * worked out from the session list the app already streams.
 *
 * An ask is yours while no agent holds it (`awaiting_with`). A paused agent counts when no turn
 * runs in it and no ask waits in it, and when the board lists it: a chat with the Director that
 * hired no one is just a chat, so it is left out, except a scheduled run (`schedule_id`) or a
 * ticket's (`ticket_id`), which nobody is there to read: it counts either way. An archived agent, and everything below it, was
 * stopped and waits for nothing.
 */
export function needsYou(sessions: Session[]): number {
  const hirers = hirersOf(sessions);
  const archived = archivedIn(sessions);
  return sessions.filter((session) => !archived.has(session.id) && waitsForYou(session, hirers)).length;
}

/** The ids of the sessions the user archived and of every session below one (`Session.archived`, up the hirers). */
export function archivedIn(sessions: readonly Session[]): Set<number> {
  const byId = new Map(sessions.map((session) => [session.id, session]));
  const archived = new Set<number>();
  for (const session of sessions) {
    for (
      let at: Session | undefined = session;
      at !== undefined;
      at = at.parent_id === null ? undefined : byId.get(at.parent_id)
    ) {
      if (at.archived) {
        archived.add(session.id);
        break;
      }
    }
  }
  return archived;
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
    (session.parent_id !== null || hirers.has(session.id) || session.schedule_id !== null || session.ticket_id !== null)
  );
}
