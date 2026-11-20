import type { BoardState } from "./bindings/BoardState";
import type { Paused } from "./bindings/Paused";
import type { Session } from "./bindings/Session";

/**
 * Statuses as one vocabulary: what a chat or an agent is doing, as a dot's tone, shape and words.
 * Pure, so `node --test` runs it; `StatusDot` draws the result.
 */
export type Tone = "accent" | "muted";

export interface Dot {
  tone: Tone;
  shape: "pulse" | "solid" | "ring";
  /** What the dot means, for screen readers. */
  label: string;
}

/** Why an agent paused, as the Agents page words it. */
export const PAUSED: Record<Paused, string> = { stopped: "Stopped", unattended: "Out of turns", budget: "Out of budget" };

/** A chat in the list: working, asking for a decision, paused, or waiting for its timer or a background command; null when idle. */
export function sessionDot(session: Session): Dot | null {
  if (session.running) return { tone: "accent", shape: "pulse", label: "working" };
  if (session.awaiting_approval !== null) return { tone: "accent", shape: "ring", label: "needs approval" };
  if (session.paused !== null) return { tone: "muted", shape: "solid", label: "paused" };
  if (session.timer !== null || session.jobs.length > 0) return { tone: "muted", shape: "ring", label: "waiting" };
  return null;
}

/** What an agent on the Agents page is doing, in a word or two; an ask names who holds it. */
export function boardText(state: BoardState, titles: ReadonlyMap<number, string>): string {
  switch (state.kind) {
    case "working":
      return "Working";
    case "asking":
      return state.held_by === null ? "Asks you" : `Asks ${titles.get(state.held_by) ?? `#${state.held_by}`}`;
    case "paused":
      return PAUSED[state.why];
    case "waiting":
      return "Waiting";
    case "idle":
      return "Idle";
  }
}

/** An agent's dot on the Agents page, worded as `boardText`; null when idle. */
export function boardDot(state: BoardState, titles: ReadonlyMap<number, string>): Dot | null {
  const label = boardText(state, titles);
  switch (state.kind) {
    case "working":
      return { tone: "accent", shape: "pulse", label };
    case "asking":
      return { tone: "accent", shape: "ring", label };
    case "paused":
      return { tone: "muted", shape: "solid", label };
    case "waiting":
      return { tone: "muted", shape: "ring", label };
    case "idle":
      return null;
  }
}
