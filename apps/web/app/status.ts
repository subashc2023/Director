import type { BoardState } from "./bindings/BoardState";
import type { KeyInfo } from "./bindings/KeyInfo";
import type { Machine } from "./bindings/Machine";
import type { Paused } from "./bindings/Paused";
import type { Session } from "./bindings/Session";

/**
 * Statuses as one vocabulary, the same in the chat list, on the Agents page, for machines and for
 * keys: a dot's tone, shape and words. Running is `info`, what waits for you is the accent, and a
 * pause, a wait or an ask an agent holds is muted. Pure, so `node --test` runs it; `StatusDot`
 * draws the result.
 */
export type Tone = "info" | "accent" | "muted" | "success" | "danger";

export interface Dot {
  tone: Tone;
  shape: "pulse" | "solid" | "ring";
  /** What the dot means, for screen readers and its tooltip. */
  label: string;
}

/** Why an agent paused, in the words its dot and the Agents page use. */
export const PAUSED: Record<Paused, string> = {
  stopped: "Stopped",
  unattended: "Out of turns",
  budget: "Waiting for money",
};

/**
 * Why a paused agent waits, above its composer. A chat waiting for money goes on by itself once
 * the team's pool has room (pool.rs); one that ran its turns on its own paused before that limit
 * went.
 */
export function pausedNote(paused: Paused): string {
  if (paused === "stopped") return "Paused: you stopped it. A message resumes it.";
  if (paused === "unattended") return "Paused after its turns on its own. A message resumes it.";
  return "Waiting for money: goes on once the team's pool has room.";
}

const WORKING: Dot = { tone: "info", shape: "pulse", label: "Working" };
export const NEEDS_YOU: Dot = { tone: "accent", shape: "solid", label: "Needs you" };
const WAITING: Dot = { tone: "muted", shape: "ring", label: "Waiting" };
const paused = (why: Paused): Dot => ({ tone: "muted", shape: "solid", label: PAUSED[why] });
/** An ask an agent holds for one of its hires, named by the holder's title. */
const asks = (holder: number, titles: ReadonlyMap<number, string>): Dot => ({
  tone: "muted",
  shape: "ring",
  label: `Asks ${titles.get(holder) ?? `#${holder}`}`,
});

/**
 * A chat in the list: working, then an ask (yours, or one an agent holds), then paused, then
 * waiting for its timer or a background command; null when idle. `titles` names the chats by id.
 */
export function sessionDot(session: Session, titles: ReadonlyMap<number, string>): Dot | null {
  if (session.running) return WORKING;
  if (session.awaiting_approval !== null) {
    return session.awaiting_with === null ? NEEDS_YOU : asks(session.awaiting_with, titles);
  }
  if (session.paused !== null) return paused(session.paused);
  if (session.timer !== null || session.jobs.length > 0) return WAITING;
  return null;
}

/** An agent on the Agents page, as `sessionDot` words a chat; null when idle. */
export function boardDot(state: BoardState, titles: ReadonlyMap<number, string>): Dot | null {
  switch (state.kind) {
    case "working":
      return WORKING;
    case "asking":
      return state.held_by === null ? NEEDS_YOU : asks(state.held_by, titles);
    case "paused":
      return paused(state.why);
    case "waiting":
      return WAITING;
    case "idle":
      return null;
  }
}

/** A machine: online, or offline. */
export function machineDot(machine: Pick<Machine, "online">): Dot {
  return machine.online
    ? { tone: "success", shape: "solid", label: "Online" }
    : { tone: "muted", shape: "ring", label: "Offline" };
}

/** A provider key: set (saved or from the environment), not set, or saved but unreadable. */
export function keyDot(key: Pick<KeyInfo, "source">): Dot {
  switch (key.source) {
    case "saved":
    case "environment":
      return { tone: "success", shape: "solid", label: "Set" };
    case "missing":
      return { tone: "muted", shape: "ring", label: "Not set" };
    case "unreadable":
      return { tone: "danger", shape: "solid", label: "Unreadable" };
  }
}
