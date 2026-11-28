import type { BoardAgent } from "./bindings/BoardAgent";
import type { Task } from "./bindings/Task";
import type { Team } from "./bindings/Team";
import type { TeamAgent } from "./bindings/TeamAgent";
import type { TeamEvent } from "./bindings/TeamEvent";
import type { TeamTotals } from "./bindings/TeamTotals";
import type { TeamWhat } from "./bindings/TeamWhat";
import { compactTokens, formatDuration } from "./format.ts";
import { ROLE_NAMES } from "./labels.ts";
import { modelAlias } from "./model-picker.ts";
import { formatCost } from "./money.ts";
import { archivedIds } from "./projects.ts";
import { argsLine } from "./tool-args.ts";

/**
 * The team view's data work (`plans/team-view.md`, Part 2): a tree's agents as timeline rows, its
 * events as segments, hand-offs and an axis that cuts idle gaps, as event rows with each tool call
 * merged with its review, the window's spend, and the task lists nested down the tree. Pure, with
 * type-only imports from bindings/, so `node --test` runs it; `team-view.tsx` draws it.
 */

type Call = Extract<TeamWhat, { kind: "call" }>;
type Tool = Extract<TeamWhat, { kind: "tool" }>;
type Review = Extract<TeamWhat, { kind: "review" }>;

/** A span of time, in epoch milliseconds. */
interface Interval {
  start: number;
  end: number;
}

/** Every segment is at least this wide, so an instant can be seen and hit. */
export const MIN_SEGMENT_PX = 2;
/** A gap between a call's reply (and its review) and its tool's start that is drawn as a wait. */
export const WAIT_GAP_MS = 2_000;
/** A span in which no agent of the tree did anything, longer than this, is cut from the axis. */
export const IDLE_GAP_MS = 120_000;
/** How wide a cut is drawn. */
export const BREAK_PX = 48;
/** Most events the page keeps, as the daemon's `TEAM_EVENTS` is the most it sends at once. */
export const KEPT_EVENTS = 4_000;

// ---- The stream ----

/**
 * What the page shows after the stream sent `next`. `fresh`: it is the first of a connection, a
 * full answer, as is any whose window has moved; the others carry only the events after the
 * previous cursor, to append, with the agents and the totals whole (`TeamFollow`).
 */
export function mergeTeam(prev: Team | null, next: Team, fresh: boolean): Team {
  if (prev === null || fresh || prev.window_start !== next.window_start) return next;
  const events = [...prev.events, ...next.events];
  const dropped = Math.max(0, events.length - KEPT_EVENTS);
  return { ...next, events: events.slice(dropped), left_out: prev.left_out + next.left_out + dropped };
}

// ---- Agents ----

/** What an agent is: its type, else its role. */
export function kindOf(agent: Pick<BoardAgent, "agent_type" | "role">): string {
  return agent.agent_type ?? ROLE_NAMES[agent.role];
}

/** "Worker #14": a name that is short and tells two agents of one type apart. */
export function tagOf(agent: Pick<BoardAgent, "agent_type" | "role" | "id">): string {
  return `${kindOf(agent)} #${agent.id}`;
}

/** The folder of each agent's project: its own first folder, else its hirer's, else none. */
export function projects(agents: readonly BoardAgent[]): Map<number, string | null> {
  const found = new Map<number, string | null>();
  for (const agent of agents) {
    found.set(agent.id, agent.folders[0] ?? (agent.hired_by === null ? null : (found.get(agent.hired_by) ?? null)));
  }
  return found;
}

/** Who a call the sentinel leaves to someone goes to: your own chat's agent asks you, a hire its hirer. */
function heldBy(agent: BoardAgent | undefined, byId: ReadonlyMap<number, BoardAgent>): string {
  const hirer = agent?.hired_by == null ? undefined : byId.get(agent.hired_by);
  if (hirer === undefined) return "you";
  return hirer.role === "foreman" ? "the Director" : `the ${ROLE_NAMES[hirer.role].toLowerCase()}`;
}

const byIdOf = (agents: readonly BoardAgent[]) => new Map(agents.map((agent) => [agent.id, agent]));

// ---- The review's words ----

/**
 * A review in a few words, for the call's row: "Rules: denied", "Jev 0.12 · ran", "Jev 0.62 →
 * reviewer <model> · medium risk · allowed", "Not reviewed · asked the manager". `asked` is who a
 * call left to someone goes to ("you", "the manager").
 */
export function reviewWords(review: Review, asked: string): string {
  const outcome = (allowed: string) =>
    review.verdict === "allow" ? allowed : review.verdict === "deny" ? "denied" : `asked ${asked}`;
  const jev = review.screen_p === null ? "Jev" : `Jev ${review.screen_p.toFixed(2)}`;
  switch (review.stage) {
    case "rule":
      return `Rules: ${outcome("allowed")}`;
    case "screen":
      return `${jev} · ${outcome("ran")}`;
    case "review": {
      const model = review.model === null ? "" : ` ${modelAlias(review.model)}`;
      const who = review.screen_p === null ? `Reviewer${model}` : `${jev} → reviewer${model}`;
      return [who, ...(review.risk === null ? [] : [`${review.risk} risk`]), outcome("allowed")].join(" · ");
    }
    case "unreviewed":
      return `Not reviewed · asked ${asked}`;
    case "allowance":
      return "Run anyway · you allowed it";
  }
}

/**
 * What a segment is drawn as. Most take their kind and their row's project colour; the three worth
 * a look have a colour of their own: "error" (a tool failed, a review denied the call), "asked"
 * (a review left the call to someone, and the wait for their answer) and "live" (running now).
 */
export type Tone = SegmentKind | "error" | "asked";

/** Who reviewed a call is in the segment's words; its colour says only how it came out. */
function reviewTone(review: Review): Tone {
  if (review.verdict === "deny") return "error";
  return review.verdict === "ask_user" || review.stage === "unreviewed" ? "asked" : "review";
}

// ---- The timeline ----

/** A row of the timeline: an agent, or all the archived ones in one. */
export type Row = { kind: "agent"; agent: BoardAgent; depth: number } | { kind: "archived"; count: number };

/**
 * The rows, depth first as the board orders the agents, with the archived agents (and those below
 * them) folded into one "Archived (n)" row at the end.
 */
export function timelineRows(agents: readonly BoardAgent[]): Row[] {
  const archived = archivedIds(agents);
  const rows: Row[] = agents
    .filter((agent) => !archived.has(agent.id))
    .map((agent): Row => ({ kind: "agent", agent, depth: agent.level }));
  return archived.size === 0 ? rows : [...rows, { kind: "archived", count: archived.size }];
}

export type SegmentKind = "call" | "review" | "tool" | "wait" | "live";

export interface Segment {
  kind: SegmentKind;
  /** The agent whose row it is on. */
  agent: number;
  /** Epoch milliseconds. */
  start: number;
  end: number;
  tone: Tone;
  /** Its start was inferred, not measured: the tooltip says "about". */
  about: boolean;
  /** The tooltip, a line each: what it was, the model, tokens, cost, how long. */
  lines: string[];
}

/** A message that crosses from one agent's row to another's. */
export interface Handoff {
  at: number;
  /** The agent it is from, and the agent whose chat it landed in. */
  from: number;
  to: number;
  sort: "brief" | "report" | "ask";
  head: string;
}

/** A running turn's segment, which grows: from `start` to the clock. */
export interface LiveSegment {
  agent: number;
  start: number;
  label: string;
}

export interface Timeline {
  rows: Row[];
  /** The row each listed agent is on. */
  rowOf: Map<number, number>;
  /** Everything stored, in the window's order; not the running turns' (`live`). */
  segments: Segment[];
  handoffs: Handoff[];
  live: LiveSegment[];
  /** When something happened, merged: what an axis cuts the gaps between. Without `live`. */
  busy: Interval[];
}

const times = (ms: number | null) => (ms === null ? [] : [formatDuration(ms)]);

/** "4.2k in (87% cached)", "310 out": what a call reported, in the parts it did. */
function tokenParts(what: Call): string[] {
  return [
    what.prompt_tokens === null ? null : `${compactTokens(what.prompt_tokens)} in${cachedShare(what)}`,
    what.completion_tokens === null ? null : `${compactTokens(what.completion_tokens)} out`,
  ].filter((part) => part !== null);
}

function callLines(what: Call, ms: number | null, measured: boolean): string[] {
  const tokens = tokenParts(what);
  return [
    `Model call · ${modelAlias(what.model)}`,
    ...(tokens.length === 0 ? [] : [tokens.join(", ")]),
    ...(ms === null ? [] : [`${measured ? "" : "about "}${formatDuration(ms)}`]),
    ...(what.cost === null ? [] : [formatCost(what.cost)]),
  ];
}

/** " (87% cached)", or nothing when none of the prompt was. */
function cachedShare(what: Call): string {
  if (
    what.prompt_tokens === null ||
    what.prompt_tokens === 0 ||
    what.cached_tokens === null ||
    what.cached_tokens === 0
  ) {
    return "";
  }
  return ` (${Math.round((what.cached_tokens / what.prompt_tokens) * 100)}% cached)`;
}

/**
 * The timeline of `team`: its rows, and the segments and hand-offs of its events (`TeamEvent`):
 * - a model call runs from `ms` before its reply; a review and a tool run likewise; a call whose
 *   `ms` was inferred (not `measured`) says "about";
 * - a wait is a gap of more than `WAIT_GAP_MS` between a call's reply (and its review, and the
 *   tool before it in the same reply) and its tool's start, "Waiting for a decision" when the
 *   review left the call to someone;
 * - a running turn is a live segment, from its newest stored entry to the clock.
 *
 * Nothing is drawn for an agent while it waits for its hires: it has no turn, so no event or live
 * segment; the hand-offs are what join its row to theirs.
 */
export function timeline(team: Pick<Team, "agents" | "events">): Timeline {
  const rows = timelineRows(team.agents.map((member) => member.agent));
  const rowOf = new Map<number, number>();
  rows.forEach((row, at) => {
    if (row.kind === "agent") rowOf.set(row.agent.id, at);
  });
  const reviews = new Map<string, TeamEvent & { what: Review }>();
  for (const event of team.events) {
    if (event.what.kind === "review") reviews.set(event.what.call_id, { ...event, what: event.what });
  }
  const segments: Segment[] = [];
  const handoffs: Handoff[] = [];
  const busy: Interval[] = [];
  /** Each agent's calls and tool results: what the waits and the running turn's label read. */
  const work = new Map<number, TeamEvent[]>();
  const worked = (event: TeamEvent) => {
    const events = work.get(event.session) ?? [];
    events.push(event);
    work.set(event.session, events);
  };
  for (const event of team.events) {
    const at = Date.parse(event.at);
    const start = at - (event.ms ?? 0);
    const what = event.what;
    const listed = rowOf.has(event.session);
    switch (what.kind) {
      case "call":
        if (listed) {
          segments.push({
            kind: "call",
            agent: event.session,
            start,
            end: at,
            tone: "call",
            about: !event.measured,
            lines: callLines(what, event.ms, event.measured),
          });
        }
        busy.push({ start, end: at });
        worked(event);
        break;
      case "compaction":
        if (listed) {
          segments.push({
            kind: "call",
            agent: event.session,
            start,
            end: at,
            tone: "call",
            about: !event.measured,
            lines: [
              `Compaction · ${modelAlias(what.model)}`,
              ...times(event.ms),
              ...(what.cost === null ? [] : [formatCost(what.cost)]),
            ],
          });
        }
        busy.push({ start, end: at });
        break;
      case "tool":
        if (listed) {
          segments.push({
            kind: "tool",
            agent: event.session,
            start,
            end: at,
            tone: what.is_error ? "error" : "tool",
            about: false,
            lines: [
              `Tool · ${what.tool}`,
              ...(what.head === "" ? [] : [argsLine(what.head)]),
              ...(what.is_error ? [`Failed${failureOf(what) === null ? "" : `: ${failureOf(what)}`}`] : []),
              ...times(event.ms),
              ...(what.spend === null ? [] : [formatCost(what.spend)]),
            ],
          });
        }
        busy.push({ start, end: at });
        worked(event);
        break;
      case "review":
        if (listed) {
          segments.push({
            kind: "review",
            agent: event.session,
            start,
            end: at,
            tone: reviewTone(what),
            about: false,
            lines: [
              `Review · ${what.tool}`,
              reviewWords(what, "someone"),
              ...times(event.ms),
              ...(what.cost === 0 ? [] : [formatCost(what.cost)]),
            ],
          });
        }
        busy.push({ start, end: at });
        break;
      case "message":
        busy.push({ start: at, end: at });
        if (what.from !== null && (what.sort === "brief" || what.sort === "report" || what.sort === "ask")) {
          handoffs.push({ at, from: what.from, to: event.session, sort: what.sort, head: what.head });
        }
        break;
      case "notice":
        busy.push({ start: at, end: at });
        break;
    }
  }

  // Waits: between a call's reply and its tools, in each agent's own order.
  for (const [agent, events] of work) {
    if (!rowOf.has(agent)) continue;
    let ready = 0;
    for (const event of [...events].sort((a, b) => entryOf(a) - entryOf(b))) {
      const at = Date.parse(event.at);
      if (event.what.kind === "call") {
        ready = at;
        continue;
      }
      if (event.what.kind !== "tool") continue;
      const review = reviews.get(event.what.call_id);
      const start = at - (event.ms ?? 0);
      const begin = Math.max(ready, review === undefined ? 0 : Date.parse(review.at));
      if (ready > 0 && start - begin > WAIT_GAP_MS) {
        const left = review !== undefined && (review.what.verdict === "ask_user" || review.what.stage === "unreviewed");
        segments.push({
          kind: "wait",
          agent,
          start: begin,
          end: start,
          tone: left ? "asked" : "wait",
          about: false,
          lines: [left ? "Waiting for a decision" : "Waiting", formatDuration(start - begin)],
        });
      }
      ready = Math.max(ready, at);
    }
  }

  return { rows, rowOf, segments, handoffs, live: liveOf(team, rowOf, work), busy };
}

const entryOf = (event: TeamEvent) => ("entry" in event.what ? event.what.entry : 0);

/** The running turns: what each is doing, from its newest stored entry. */
function liveOf(
  team: Pick<Team, "agents">,
  rowOf: ReadonlyMap<number, number>,
  work: ReadonlyMap<number, TeamEvent[]>,
): LiveSegment[] {
  return team.agents.flatMap(({ agent, live }): LiveSegment[] => {
    if (live === null || !rowOf.has(agent.id)) return [];
    const start = Date.parse(live.since);
    if (live.waiting_for_slot) return [{ agent: agent.id, start, label: "Waiting for a slot" }];
    // A tool of the newest reply that has no result yet is what runs; else the next call.
    const events = [...(work.get(agent.id) ?? [])].sort((a, b) => entryOf(a) - entryOf(b));
    const index = events.findLastIndex((event) => event.what.kind === "call");
    const call = events[index]?.what;
    const done = events.length - index - 1;
    const running = call?.kind === "call" ? call.tools[done] : undefined;
    return [
      {
        agent: agent.id,
        start,
        label: running === undefined ? `Calling ${modelAlias(agent.model)}` : `Running ${running}`,
      },
    ];
  });
}

/** `live` as segments that end at `now`. */
export function liveSegments(live: readonly LiveSegment[], now: number): Segment[] {
  return live.map((item) => ({
    kind: "live",
    agent: item.agent,
    start: item.start,
    end: Math.max(now, item.start),
    tone: "live",
    about: false,
    lines: [item.label, formatDuration(Math.max(0, now - item.start))],
  }));
}

// ---- The axis ----

/** A stretch of the axis: time scaled to the panel's width, or an idle gap cut to `BREAK_PX`. */
export interface Piece {
  from: number;
  to: number;
  gap: boolean;
  /** Where it starts, and how wide it is, in px. */
  x: number;
  w: number;
}

export interface Axis {
  pieces: Piece[];
  /** The whole axis, in px. */
  width: number;
}

/**
 * The time axis for what happened in `busy`, up to `end` (the clock, while a turn runs; else
 * null), fitted to `width` px: gaps of more than `IDLE_GAP_MS` between one thing and the next
 * become breaks, and the rest of the width is shared among the stretches in between by their
 * length. With nothing, a second.
 */
export function axisOf(busy: readonly Interval[], end: number | null, width: number): Axis {
  const sorted = [...busy, ...(end === null ? [] : [{ start: end, end }])].sort((a, b) => a.start - b.start);
  const pieces: Omit<Piece, "x" | "w">[] = [];
  let reach = sorted[0]?.start ?? 0;
  let from = reach;
  for (const item of sorted) {
    if (item.start - reach > IDLE_GAP_MS) {
      pieces.push({ from, to: reach, gap: false }, { from: reach, to: item.start, gap: true });
      from = item.start;
    }
    reach = Math.max(reach, item.end);
  }
  pieces.push({ from, to: Math.max(reach, from + 1_000), gap: false });
  const breaks = pieces.filter((piece) => piece.gap).length;
  const total = pieces.filter((piece) => !piece.gap).reduce((sum, piece) => sum + (piece.to - piece.from), 0);
  const scale = Math.max(0, width - breaks * BREAK_PX) / total;
  let x = 0;
  return {
    pieces: pieces.map((piece) => {
      const w = piece.gap ? BREAK_PX : (piece.to - piece.from) * scale;
      const placed = { ...piece, x, w };
      x += w;
      return placed;
    }),
    width,
  };
}

/** Where time `t` falls on the axis, in px; inside a break, proportionally across it. */
export function xAt(axis: Axis, t: number): number {
  for (const piece of axis.pieces) {
    if (t <= piece.to)
      return (
        piece.x +
        (piece.to === piece.from ? 0 : (Math.max(t, piece.from) - piece.from) / (piece.to - piece.from)) * piece.w
      );
  }
  return axis.width;
}

/** A segment's place on the axis: at least `MIN_SEGMENT_PX` wide. */
export function place(axis: Axis, start: number, end: number): { x: number; w: number } {
  const x = xAt(axis, start);
  return { x, w: Math.max(MIN_SEGMENT_PX, xAt(axis, end) - x) };
}

/** "3 h", "12 min", "2 d": how long a cut gap was. */
export function gapLabel(ms: number): string {
  const minutes = Math.round(ms / 60_000);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.round(minutes / 60);
  return hours < 48 ? `${hours} h` : `${Math.round(hours / 24)} d`;
}

const TICK_STEPS_S = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 21600, 43200, 86400];

/** Clock ticks along the stretches of time, about every `spacing` px; none inside a break. */
export function ticks(axis: Axis, spacing = 90): { x: number; t: number; seconds: boolean }[] {
  const out: { x: number; t: number; seconds: boolean }[] = [];
  for (const piece of axis.pieces) {
    if (piece.gap || piece.to <= piece.from) continue;
    const pxPerS = (piece.w / (piece.to - piece.from)) * 1000;
    const step = TICK_STEPS_S.find((s) => s * pxPerS >= spacing) ?? 86400;
    for (let t = Math.ceil(piece.from / (step * 1000)) * step * 1000; t <= piece.to; t += step * 1000) {
      out.push({ x: xAt(axis, t), t, seconds: step < 60 });
    }
  }
  return out;
}

// ---- Event rows ----

export type EventKind = "message" | "call" | "tool" | "compaction" | "notice" | "review";

/** Who the money went to. */
export interface Spend {
  who: "Model" | "Jev" | "Reviewer" | "Tool";
  nanos: number;
}

/** One row of the Events tab: an event, or a tool call and its review together. */
export interface EventRow {
  key: string;
  session: number;
  /** When it ended, or happened. */
  at: string;
  kind: EventKind;
  /** What it is: the model by its short name (`modelAlias`), the tool, who a message is from. */
  label: string;
  /** A model's whole id, for the label's tooltip; null for the rest. */
  full: string | null;
  /** The rest in a line: the tokens, the arguments as `argsLine` words them, the message's first line. */
  head: string;
  ms: number | null;
  /** `ms` was inferred (a call without a measured time). */
  about: boolean;
  /** The sentinel's review of a tool call, in words. */
  review: string | null;
  /** A tool call that failed: the row says so in a word, and its name stays the text's colour. */
  error: boolean;
  /** Why it failed, in a line; null when it worked, or the daemon didn't say. */
  reason: string | null;
  spend: Spend[];
}

export type EventFilter = "all" | "failed" | "calls" | "tools" | "sentinel" | "messages";

/** Whether `row` shows under `filter`, and, when `only` is an agent's id, only if it is that agent's. */
export function showsRow(row: EventRow, filter: EventFilter, only: number | null): boolean {
  if (only !== null && row.session !== only) return false;
  switch (filter) {
    case "all":
      return true;
    case "failed":
      return row.error;
    case "calls":
      return row.kind === "call" || row.kind === "compaction";
    case "tools":
      return row.kind === "tool" || row.kind === "review";
    case "sentinel":
      return row.review !== null;
    case "messages":
      return row.kind === "message";
  }
}

const MESSAGES = { yours: "You", wake: "Timer", brief: "Brief", report: "Report", ask: "Ask" } as const;

/**
 * What Jev's and the reviewer's calls cost for `review`, split as the daemon's totals split it
 * (`totals` in chat/api/team.rs): Jev's part is `screen_cost`, or all of a review from before it
 * that Jev decided; the rest is the reviewer's, whatever the stage (a reply it couldn't read is
 * paid).
 */
function sentinelSpend(review: Review): Spend[] {
  const jev = review.screen_cost ?? (review.stage === "screen" ? review.cost : 0);
  const reviewer = review.cost - jev;
  return [
    ...(jev > 0 ? [{ who: "Jev" as const, nanos: jev }] : []),
    ...(reviewer > 0 ? [{ who: "Reviewer" as const, nanos: reviewer }] : []),
  ];
}

/**
 * Why a tool failed, in a line, without its own name in front: tools start their errors with it
 * ("shell: no such folder"), and the row has just said it.
 */
export function failureOf(what: Pick<Tool, "tool" | "error">): string | null {
  if (what.error == null) return null;
  const named = `${what.tool}: `;
  return what.error.startsWith(named) ? what.error.slice(named.length) : what.error;
}

function callHead(what: Call): string {
  return [...tokenParts(what), ...(what.tools.length === 0 ? [] : [`→ ${what.tools.join(", ")}`])].join(" · ");
}

/**
 * The events of a tree as rows, newest first. A tool call and its review (the same `call_id`) are
 * one row, worded by `reviewWords`, with Jev's spend and the reviewer's apart; a review whose
 * call has no result yet (it waits for a decision) is a row of its own.
 */
export function eventRows(events: readonly TeamEvent[], agents: readonly BoardAgent[]): EventRow[] {
  const byId = byIdOf(agents);
  const name = (id: number | null) => {
    const agent = id === null ? undefined : byId.get(id);
    return agent === undefined ? `#${id}` : tagOf(agent);
  };
  const reviews = new Map<string, TeamEvent & { what: Review }>();
  for (const event of events) {
    if (event.what.kind === "review") reviews.set(event.what.call_id, { ...event, what: event.what });
  }
  const merged = new Set<string>();
  const rows: EventRow[] = [];
  for (const event of events) {
    const { what } = event;
    const base = {
      session: event.session,
      at: event.at,
      ms: event.ms,
      about: event.ms !== null && !event.measured,
      review: null,
      error: false,
      reason: null,
      full: null,
      spend: [],
    };
    switch (what.kind) {
      case "message":
        rows.push({
          ...base,
          key: `m${what.entry}`,
          kind: "message",
          label:
            what.from === null || what.sort === "wake"
              ? MESSAGES[what.sort]
              : `${MESSAGES[what.sort]} from ${name(what.from)}`,
          head: what.head,
        });
        break;
      case "call":
        rows.push({
          ...base,
          key: `c${what.entry}`,
          kind: "call",
          label: modelAlias(what.model),
          full: what.model,
          head: callHead(what),
          spend: what.cost === null ? [] : [{ who: "Model", nanos: what.cost }],
        });
        break;
      case "compaction":
        rows.push({
          ...base,
          key: `z${what.entry}`,
          kind: "compaction",
          label: `Compaction · ${modelAlias(what.model)}`,
          full: what.model,
          head: `${compactTokens(what.tokens_before)} tokens summarized`,
          spend: what.cost === null ? [] : [{ who: "Model", nanos: what.cost }],
        });
        break;
      case "tool": {
        const review = reviews.get(what.call_id);
        if (review !== undefined) merged.add(what.call_id);
        rows.push({
          ...base,
          key: `t${what.entry}`,
          kind: "tool",
          label: what.tool,
          head: argsLine(what.head),
          error: what.is_error,
          reason: failureOf(what),
          review: review === undefined ? null : reviewWords(review.what, heldBy(byId.get(event.session), byId)),
          spend: [
            ...(review === undefined ? [] : sentinelSpend(review.what)),
            ...(what.spend === null || what.spend === 0 ? [] : [{ who: "Tool" as const, nanos: what.spend }]),
          ],
        });
        break;
      }
      case "notice":
        rows.push({ ...base, key: `n${what.entry}`, kind: "notice", label: "Notice", head: what.text });
        break;
      case "review":
        break;
    }
  }
  for (const [callId, event] of reviews) {
    if (merged.has(callId)) continue;
    rows.push({
      session: event.session,
      at: event.at,
      ms: event.ms,
      about: false,
      key: `r${callId}`,
      kind: "review",
      label: event.what.tool,
      head: "",
      review: reviewWords(event.what, heldBy(byId.get(event.session), byId)),
      error: false,
      reason: null,
      full: null,
      spend: sentinelSpend(event.what),
    });
  }
  return rows.sort((a, b) => (a.at < b.at ? 1 : a.at > b.at ? -1 : 0));
}

/**
 * The window's spend in a line each: models, Jev's screens, the reviews Jev passed on, and paid
 * tool work when there was any.
 */
export function totalsLines(totals: TeamTotals): string[] {
  const plural = (count: number, one: string) => `${count} ${one}${count === 1 ? "" : "s"}`;
  return [
    `Models ${formatCost(totals.models)}`,
    `Jev ${plural(totals.screens, "screen")} · ${formatCost(totals.screen_cost)}`,
    `Reviewer ${plural(totals.reviews, "review")} · ${formatCost(totals.review_cost)}`,
    ...(totals.tools === 0 ? [] : [`Tool work ${formatCost(totals.tools)}`]),
  ];
}

// ---- Tasks ----

/** "3/7 · Add the API route": the tasks done of those not dropped, and the one being worked on. */
export function progress(tasks: readonly Task[]): string | null {
  const live = tasks.filter((task) => task.status !== "dropped");
  if (live.length === 0) return null;
  const done = live.filter((task) => task.status === "done").length;
  const now = live.find((task) => task.status === "working");
  return now === undefined ? `${done}/${live.length}` : `${done}/${live.length} · ${now.title}`;
}

/** An agent's task list, each task that was handed out opening into that agent's own branch. */
export interface TaskBranch {
  agent: BoardAgent;
  items: { task: Task; branch: TaskBranch | null }[];
  /** Its hires that no task of its list names: the user still sees what they are. */
  others: TaskBranch[];
}

/**
 * The task lists of the tree below `rootId`, nested: a task with an `agent` opens into that
 * agent's own list, and so on down; an agent with no list is a branch with no items, which the
 * view shows by its state and title. A hire no task names is listed after the tasks, as
 * `others`. Null when `rootId` isn't among `agents`.
 */
export function taskTree(agents: readonly BoardAgent[], rootId: number): TaskBranch | null {
  const byId = byIdOf(agents);
  const seen = new Set<number>();
  const branch = (agent: BoardAgent): TaskBranch => {
    seen.add(agent.id);
    const items = agent.tasks.map((task) => {
      const below = task.agent === null ? undefined : byId.get(task.agent);
      return { task, branch: below === undefined || seen.has(below.id) ? null : branch(below) };
    });
    const others = agents.filter((other) => other.hired_by === agent.id && !seen.has(other.id)).map(branch);
    return { agent, items, others };
  };
  const root = byId.get(rootId);
  return root === undefined ? null : branch(root);
}

/** The agents of `team`, as the board lists them. */
export const agentsOf = (agents: readonly TeamAgent[]): BoardAgent[] => agents.map((member) => member.agent);
