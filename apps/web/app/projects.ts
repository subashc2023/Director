import type { BoardAgent } from "./bindings/BoardAgent";

/**
 * The Agents page as cards (`plans/unified-director.md`, Part 4): one for each chat with the
 * Director and each manager, with the agents it hired as rows, and each project in a colour of its
 * own. Pure, with type-only imports, so `node --test` runs it; `routes/agents.tsx` draws it.
 */

/** One of the four `hue-*` colours (themes.ts): the left edge of a project's cards. */
export type Hue = 1 | 2 | 3 | 4;

const HUES: readonly Hue[] = [1, 2, 3, 4];

/**
 * The colour of the project in folder `path`, by a hash of its path (32-bit FNV-1a): the same
 * folder always gets the same one, so it doesn't change as agents come and go.
 */
export function projectHue(path: string): Hue {
  let hash = 0x811c9dc5;
  for (let at = 0; at < path.length; at++) {
    hash ^= path.charCodeAt(at);
    hash = Math.imul(hash, 0x01000193);
  }
  return HUES[(hash >>> 0) % HUES.length] ?? 1;
}

/** A card: a chat with the Director or a manager, and the agents it hired. */
export interface Card {
  agent: BoardAgent;
  /** The agents it hired, in the board's order; a manager among them has a card of its own too. */
  hires: BoardAgent[];
  /** Its project, a manager's first folder; null for the Director and a worker. */
  project: string | null;
  /** It or one of its hires waits for you: an ask you hold, or a pause. Never for an archived card. */
  needsYou: boolean;
  /** The user archived it, or an agent above it: it was stopped. */
  archived: boolean;
}

/** Waits for the user: an ask nobody below them holds, or a pause, which a message ends. */
function waitsForYou(agent: BoardAgent): boolean {
  return (agent.state.kind === "asking" && agent.state.held_by === null) || agent.state.kind === "paused";
}

/**
 * The ids of the agents the user archived and of every agent below them. `BoardAgent::archived`
 * marks only the one archived, so the rest are found through their hirers (`agents` is depth first).
 */
export function archivedIds(agents: readonly BoardAgent[]): Set<number> {
  const archived = new Set<number>();
  for (const agent of agents) {
    if (agent.archived || (agent.hired_by !== null && archived.has(agent.hired_by))) archived.add(agent.id);
  }
  return archived;
}

/**
 * The board's agents as cards: one for each chat with the Director and each manager, yours or
 * hired; a worker is a row in its hirer's card, or has a card of its own when its hirer isn't
 * listed. Cards that need you come first, the rest in the board's order (the most recently active
 * tree first), and the archived ones last.
 */
export function cards(agents: readonly BoardAgent[]): Card[] {
  const listed = new Set(agents.map((agent) => agent.id));
  const archived = archivedIds(agents);
  const all = agents
    .filter((agent) => agent.role !== "worker" || agent.hired_by === null || !listed.has(agent.hired_by))
    .map((agent): Card => {
      const hires = agents.filter((other) => other.hired_by === agent.id);
      const gone = archived.has(agent.id);
      return {
        agent,
        hires,
        project: agent.role === "manager" ? (agent.folders[0] ?? null) : null,
        needsYou: !gone && [agent, ...hires].some((member) => !archived.has(member.id) && waitsForYou(member)),
        archived: gone,
      };
    });
  return [
    ...all.filter((card) => card.needsYou),
    ...all.filter((card) => !card.needsYou && !card.archived),
    ...all.filter((card) => card.archived),
  ];
}

/** `part` of `whole`, from 0 to 1, for a meter; null without a whole to measure against. */
export function share(part: number, whole: number | null): number | null {
  if (whole === null || whole <= 0) return null;
  return Math.min(1, Math.max(0, part / whole));
}
