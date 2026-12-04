import { ChevronRight } from "lucide-react";
import { Fragment, useState } from "react";
import { Link } from "react-router";
import type { ChatEntry } from "./bindings/ChatEntry";
import {
  AgentMessage,
  type Approval,
  EntryView,
  type LiveCall,
  LiveReply,
  type Rerun,
  TellMessage,
  type ToolResult,
} from "./entry-view";
import { ICON_SIZE } from "./icons";
import { type MessageActions, ReplyActions, type Turn, type UserEntry, UserMessage } from "./message-actions";

/** A turn is a user message and everything the Director did in answer to it. */
function groupTurns(entries: ChatEntry[]): Turn[] {
  const turns: Turn[] = [];
  for (const entry of entries) {
    const current = turns.at(-1);
    if (entry.kind === "user" || current === undefined) turns.push([entry]);
    else current.push(entry);
  }
  return turns;
}

/** Whether `turn` began with a message an agent wrote: a brief, a report, an ask, or the chat's own timer or job. */
function agentsTurn(turn: Turn): boolean {
  const first = turn[0];
  return first.kind === "user" && first.from !== null;
}

/** A run of turns that agents' messages started. */
type Stretch = [Turn, ...Turn[]];

/** A turn shown whole, or a stretch, folded. */
type Group = { kind: "turn"; turn: Turn } | { kind: "stretch"; turns: Stretch };

/** `turns` with each run of turns that agents' messages started made one stretch. */
function groupStretches(turns: Turn[]): Group[] {
  const groups: Group[] = [];
  for (const turn of turns) {
    const last = groups.at(-1);
    if (!agentsTurn(turn)) groups.push({ kind: "turn", turn });
    else if (last?.kind === "stretch") last.turns.push(turn);
    else groups.push({ kind: "stretch", turns: [turn] });
  }
  return groups;
}

type Reply = Exclude<ChatEntry, UserEntry>;

/**
 * What a folded stretch still shows, in order: what the Director said to the user (the reply that
 * ended the work, and its `user_tell` calls), notices, and the reply whose call waits for approval.
 */
function toldIn(turns: Stretch, approval: Approval | null): Reply[] {
  return turns.flat().filter((entry): entry is Reply => {
    if (entry.kind === "notice") return true;
    if (entry.kind !== "assistant") return false;
    return entry.to_user || entry.tool_calls.some((call) => call.name === "user_tell" || call.id === approval?.callId);
  });
}

/** How long a stretch took, in a few characters: "<1 min", "14 min", "2 h 5 min". */
function stretchTime(turns: Stretch): string {
  const from = Date.parse(turns[0][0].created_at);
  const to = Date.parse(turns.at(-1)?.at(-1)?.created_at ?? turns[0][0].created_at);
  const minutes = Math.round((to - from) / 60_000);
  if (minutes < 1) return "<1 min";
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

/** A finished stretch in a few words: how long it took, and how many reports came in. */
function stretchLabel(turns: Stretch, sessionId: number): string {
  const reports = turns.filter((turn) => {
    const first = turn[0];
    return first.kind === "user" && first.from !== null && first.from !== sessionId;
  }).length;
  const time = stretchTime(turns);
  return reports === 0 ? time : `${time} · ${reports} ${reports === 1 ? "report" : "reports"}`;
}

/**
 * How a chat nobody hired shows its agents' turns (`plans/shared-pages.md`): folded, with what was
 * said to the user. `working`: how many agents below it are working now.
 */
export interface Fold {
  working: number;
}

/**
 * A chat's turns: each user message, or an agent's, and the reply under it, with the streamed
 * copy of the reply in flight (`live`) until the reply itself is among the entries. `running`: the
 * last turn is still being answered. `approval` is the call waiting for the user, if one is.
 * Without `rerun` and `actions` (a chat shared with you), it is read only. With `fold` (a chat
 * nobody hired), each run of turns agents' messages started is one row that opens in place, and
 * under it only what the Director said to the user, the notices, and a call waiting for approval.
 */
export function Transcript({
  sessionId,
  entries,
  running,
  live,
  approval,
  rerun,
  actions,
  fold = null,
}: {
  sessionId: number;
  entries: ChatEntry[];
  running: boolean;
  live: LiveCall | null;
  approval: Approval | null;
  rerun: Rerun | null;
  actions: MessageActions | null;
  fold?: Fold | null;
}) {
  /** The finished turn whose reply's actions are open in a sheet: its first entry's id. */
  const [replySheet, setReplySheet] = useState<number | null>(null);
  /** The stretches opened by hand, by their first entry's id. */
  const [opened, setOpened] = useState<ReadonlySet<number>>(new Set());
  const results = new Map<string, ToolResult>();
  for (const entry of entries) {
    if (entry.kind === "tool_result") results.set(entry.tool_call_id, entry);
  }
  const called = new Set<string>();
  for (const entry of entries) {
    if (entry.kind === "assistant") for (const call of entry.tool_calls) called.add(call.id);
  }
  const turns = groupTurns(entries);
  const lastTurn = turns.at(-1);
  const lastEntryId = entries.at(-1)?.id ?? 0;
  // The streamed copy of a reply shows until the reply itself is among the entries.
  const streaming =
    running &&
    live !== null &&
    (live.thinking !== "" || live.text !== "") &&
    !(live.entry !== null && lastEntryId >= live.entry)
      ? live
      : null;
  // The newest thinking block stays open; the one before folds when a newer one starts streaming.
  const openThinking =
    streaming !== null && streaming.thinking !== ""
      ? null
      : (entries.findLast((entry) => entry.kind === "assistant" && entry.thinking !== null)?.id ?? null);

  const entryView = (entry: Reply, answering: boolean, onHold: (() => void) | null) => (
    <EntryView
      key={entry.id}
      entry={entry}
      results={results}
      called={called}
      thinkingOpen={entry.id === openThinking}
      running={answering}
      approval={approval}
      rerun={rerun}
      onHold={onHold}
    />
  );

  const turnView = (turn: Turn) => {
    const answering = running && turn === lastTurn;
    const first = turn[0];
    const id = first.id;
    // Only a turn's first entry can be a user message (groupTurns starts a turn at each).
    const reply = turn.filter((entry): entry is Reply => entry.kind !== "user");
    const streamed = answering ? streaming : null;
    return (
      // data-turn: the rail finds a user message's turn by the message's id.
      <section key={id} className="turn" data-turn={id}>
        {first.kind === "user" &&
          (first.from === null ? (
            <UserMessage sessionId={sessionId} entry={first} actions={actions} />
          ) : (
            <AgentMessage entry={first} from={first.from === sessionId ? null : first.from} />
          ))}
        {answering && live?.waiting === true && (
          <p className="muted" role="status">
            Waiting for a free slot
          </p>
        )}
        {/* Every model call of the turn in one column, its actions under the last. */}
        {(reply.length > 0 || streamed !== null) && (
          <div className="reply">
            <div className="reply-body">
              {reply.map((entry) => entryView(entry, answering, answering ? null : () => setReplySheet(id)))}
              {streamed !== null && <LiveReply live={streamed} />}
            </div>
            {!answering && (
              <ReplyActions turn={turn} sheet={replySheet === id} onSheetClose={() => setReplySheet(null)} />
            )}
          </div>
        )}
      </section>
    );
  };

  /** One thing a folded stretch still shows: a reply said to the user with its actions, a `user_tell`, a notice. */
  const toldView = (entry: Reply, answering: boolean) => {
    const asking = entry.kind === "assistant" && entry.tool_calls.some((call) => call.id === approval?.callId);
    const said = entry.kind === "assistant" && !entry.to_user && !asking;
    return (
      <section key={entry.id} className="turn told-turn">
        <div className="reply">
          <div className="reply-body">
            {said ? (
              // Only its messages to the user: the rest of the reply was said to its agents.
              <div className="msg assistant">
                {entry.tool_calls
                  .filter((call) => call.name === "user_tell")
                  .map((call) => (
                    <TellMessage key={call.id} args={call.arguments} />
                  ))}
              </div>
            ) : (
              entryView(entry, answering, () => setReplySheet(entry.id))
            )}
          </div>
          {entry.kind === "assistant" && entry.to_user && (
            <ReplyActions turn={[entry]} sheet={replySheet === entry.id} onSheetClose={() => setReplySheet(null)} />
          )}
        </div>
      </section>
    );
  };

  const stretchView = (stretch: Stretch, working: number) => {
    const id = stretch[0][0].id;
    const open = opened.has(id);
    const latest = lastTurn !== undefined && stretch.includes(lastTurn);
    const now = latest && (running || working > 0);
    const label = now
      ? working > 0
        ? `Working · ${working} ${working === 1 ? "agent" : "agents"}`
        : "Working"
      : stretchLabel(stretch, sessionId);
    const toggle = () =>
      setOpened((current) => {
        const next = new Set(current);
        if (open) next.delete(id);
        else next.add(id);
        return next;
      });
    return (
      <Fragment key={`stretch-${id}`}>
        <div className="fold">
          <button type="button" className="fold-toggle muted" aria-expanded={open} onClick={toggle}>
            <ChevronRight className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
            <span className={now ? "glow" : undefined}>{label}</span>
          </button>
          <Link to={`/team/${sessionId}`} className="fold-link small">
            Team
          </Link>
        </div>
        {open ? stretch.map(turnView) : toldIn(stretch, approval).map((entry) => toldView(entry, running && latest))}
      </Fragment>
    );
  };

  if (fold === null) return turns.map(turnView);
  return groupStretches(turns).map((group) =>
    group.kind === "turn" ? turnView(group.turn) : stretchView(group.turns, fold.working),
  );
}
