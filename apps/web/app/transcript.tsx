import { useState } from "react";
import type { ChatEntry } from "./bindings/ChatEntry";
import {
  AgentMessage,
  type Approval,
  EntryView,
  type LiveCall,
  LiveReply,
  type Rerun,
  type ToolResult,
} from "./entry-view";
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

/**
 * A chat's turns: each user message, or an agent's, and the reply under it, with the streamed
 * copy of the reply in flight (`live`) until the reply itself is among the entries. `running`: the
 * last turn is still being answered. `approval` is the call waiting for the user, if one is.
 * Without `rerun` and `actions` (a chat shared with you), it is read only.
 */
export function Transcript({
  sessionId,
  entries,
  running,
  live,
  approval,
  rerun,
  actions,
}: {
  sessionId: number;
  entries: ChatEntry[];
  running: boolean;
  live: LiveCall | null;
  approval: Approval | null;
  rerun: Rerun | null;
  actions: MessageActions | null;
}) {
  /** The finished turn whose reply's actions are open in a sheet: its first entry's id. */
  const [replySheet, setReplySheet] = useState<number | null>(null);
  const results = new Map<string, ToolResult>();
  for (const entry of entries) {
    if (entry.kind === "tool_result") results.set(entry.tool_call_id, entry);
  }
  const called = new Set<string>();
  for (const entry of entries) {
    if (entry.kind === "assistant") for (const call of entry.tool_calls) called.add(call.id);
  }
  const turns = groupTurns(entries);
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

  return turns.map((turn, index) => {
    const answering = running && index === turns.length - 1;
    const first = turn[0];
    const id = first.id;
    // Only a turn's first entry can be a user message (groupTurns starts a turn at each).
    const reply = turn.filter((entry): entry is Exclude<ChatEntry, UserEntry> => entry.kind !== "user");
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
              {reply.map((entry) => (
                <EntryView
                  key={entry.id}
                  entry={entry}
                  results={results}
                  called={called}
                  thinkingOpen={entry.id === openThinking}
                  running={answering}
                  approval={approval}
                  rerun={rerun}
                  onHold={answering ? null : () => setReplySheet(id)}
                />
              ))}
              {streamed !== null && <LiveReply live={streamed} />}
            </div>
            {!answering && (
              <ReplyActions turn={turn} sheet={replySheet === id} onSheetClose={() => setReplySheet(null)} />
            )}
          </div>
        )}
      </section>
    );
  });
}
