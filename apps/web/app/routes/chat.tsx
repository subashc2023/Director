import { useEffect, useRef, useState } from "react";
import { api, ApiError } from "../api";
import type { ChatEntry } from "../bindings/ChatEntry";
import type { ChatState } from "../bindings/ChatState";
import type { NewChatMessage } from "../bindings/NewChatMessage";
import { formatUsd } from "../money";
import type { Route } from "./+types/chat";

/** How often a running turn is polled for new entries. */
const POLL_MS = 1000;

type ToolResult = Extract<ChatEntry, { kind: "tool_result" }>;
/** Never empty; its first entry is the user message (except in a page that starts mid-turn). */
type Turn = [ChatEntry, ...ChatEntry[]];

export function clientLoader(): Promise<ChatState> {
  return api<ChatState>("/chat");
}

/** `entries` plus the `incoming` ones that are newer than its last. Ids only ever grow. */
function append(entries: ChatEntry[], incoming: ChatEntry[]): ChatEntry[] {
  const last = entries.at(-1)?.id ?? 0;
  const fresh = incoming.filter((entry) => entry.id > last);
  return fresh.length === 0 ? entries : [...entries, ...fresh];
}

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

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export default function Chat({ loaderData }: Route.ComponentProps) {
  const [entries, setEntries] = useState(loaderData.entries);
  const [running, setRunning] = useState(loaderData.running);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pollError, setPollError] = useState<string | null>(null);
  const lastId = useRef(0);
  const end = useRef<HTMLDivElement>(null);

  useEffect(() => {
    lastId.current = entries.at(-1)?.id ?? 0;
    end.current?.scrollIntoView({ block: "end" });
  }, [entries]);

  // While a turn runs, ask only for what's new. Each request starts after the previous one
  // finished, so a slow daemon is never hit with overlapping polls.
  useEffect(() => {
    if (!running) {
      setStopping(false);
      return;
    }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const state = await api<ChatState>(`/chat?after=${lastId.current}`);
        if (cancelled) return;
        setEntries((current) => append(current, state.entries));
        setRunning(state.running);
        setPollError(null);
      } catch (cause) {
        if (cancelled) return;
        setPollError(errorText(cause));
      }
      timer = setTimeout(poll, POLL_MS);
    };
    timer = setTimeout(poll, POLL_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [running]);

  async function send() {
    if (draft.trim() === "" || running || sending) return;
    setSending(true);
    setError(null);
    const input: NewChatMessage = { text: draft };
    try {
      const entry = await api<ChatEntry>("/chat", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(input),
      });
      setEntries((current) => append(current, [entry]));
      setDraft("");
      setRunning(true);
    } catch (cause) {
      setError(errorText(cause));
      // Another client's turn is running; follow it.
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
    } finally {
      setSending(false);
    }
  }

  async function stop() {
    setStopping(true);
    try {
      await api<void>("/chat/stop", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: "{}",
      });
    } catch (cause) {
      setStopping(false);
      setError(errorText(cause));
    }
  }

  const results = new Map<string, ToolResult>();
  for (const entry of entries) {
    if (entry.kind === "tool_result") results.set(entry.tool_call_id, entry);
  }
  const called = new Set<string>();
  for (const entry of entries) {
    if (entry.kind === "assistant") for (const call of entry.tool_calls) called.add(call.id);
  }
  const turns = groupTurns(entries);

  return (
    <>
      <h1>Chat</h1>
      <p className="muted">
        The Director thinks with <code>{loaderData.model}</code>.
      </p>
      <div className="transcript" role="log" aria-live="polite" aria-label="Conversation">
        {turns.length === 0 && (
          <p>Say hello. The Director can list and create projects and check OpenRouter spend.</p>
        )}
        {turns.map((turn, index) => (
          <section key={turn[0].id} className="turn">
            {turn.map((entry) => (
              <EntryView
                key={entry.id}
                entry={entry}
                results={results}
                called={called}
                running={running && index === turns.length - 1}
              />
            ))}
            <TurnTotal turn={turn} />
          </section>
        ))}
        <div ref={end} />
      </div>
      {pollError && (
        <p role="alert" className="error">
          Lost touch with directord, retrying: {pollError}
        </p>
      )}
      <form
        className="composer"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        {/* maxLength mirrors MAX_USER_CHARS in crates/directord/src/chat.rs */}
        <textarea
          aria-label="Message to the Director"
          placeholder="Message the Director. Enter sends, Shift+Enter adds a line."
          rows={3}
          maxLength={20000}
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              void send();
            }
          }}
        />
        <div className="row">
          <button type="submit" disabled={running || sending || draft.trim() === ""}>
            Send
          </button>
          {running && (
            <button type="button" onClick={() => void stop()} disabled={stopping}>
              {stopping ? "Stopping…" : "Stop"}
            </button>
          )}
          {running && <span className="muted">The Director is working…</span>}
        </div>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </form>
    </>
  );
}

function EntryView({
  entry,
  results,
  called,
  running,
}: {
  entry: ChatEntry;
  results: Map<string, ToolResult>;
  called: Set<string>;
  running: boolean;
}) {
  switch (entry.kind) {
    case "user":
      return <div className="msg user">{entry.text}</div>;
    case "notice":
      return (
        <div className="notice" role="status">
          {entry.text}
        </div>
      );
    case "tool_result":
      // Normally shown inside its call; this is a result whose call isn't in the page.
      return called.has(entry.tool_call_id) ? null : (
        <ToolRow name={entry.tool_name} args={null} result={entry} running={false} />
      );
    case "assistant":
      return (
        <div className="msg assistant">
          {entry.text !== null && <div className="text">{entry.text}</div>}
          {entry.text === null && entry.tool_calls.length === 0 && (
            <div className="muted">(no reply)</div>
          )}
          {entry.tool_calls.map((call) => (
            <ToolRow
              key={call.id}
              name={call.name}
              args={call.arguments}
              result={results.get(call.id) ?? null}
              running={running}
            />
          ))}
          <div className="meta">
            {entry.model} ·{" "}
            {entry.cost === null ? "cost not reported" : formatUsd(entry.cost)}
            {entry.prompt_tokens !== null && entry.completion_tokens !== null && (
              <>
                {" "}
                · {entry.prompt_tokens} in, {entry.completion_tokens} out
              </>
            )}
          </div>
        </div>
      );
  }
}

function ToolRow({
  name,
  args,
  result,
  running,
}: {
  name: string;
  args: string | null;
  result: ToolResult | null;
  running: boolean;
}) {
  const status = result === null ? (running ? "running…" : "no result") : result.is_error ? "error" : "ok";
  return (
    <details className={result?.is_error ? "call failed" : "call"}>
      <summary>
        <code>{name}</code> <span className="muted">{status}</span>
      </summary>
      {args !== null && (
        <>
          <div className="label">Arguments</div>
          <pre>{prettyJson(args)}</pre>
        </>
      )}
      {result !== null && (
        <>
          <div className="label">Result</div>
          <pre>{prettyJson(result.output)}</pre>
        </>
      )}
    </details>
  );
}

/** Indents `text` if it is JSON; the model's arguments may not be, so otherwise it is as is. */
function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function TurnTotal({ turn }: { turn: ChatEntry[] }) {
  let nanos = 0;
  let calls = 0;
  let unpriced = 0;
  for (const entry of turn) {
    if (entry.kind !== "assistant") continue;
    calls += 1;
    if (entry.cost === null) unpriced += 1;
    else nanos += entry.cost;
  }
  if (calls === 0) return null;
  return (
    <div className="total">
      This turn: {formatUsd(nanos)} over {calls} model {calls === 1 ? "call" : "calls"}
      {unpriced > 0 && ` (${unpriced} without a reported cost)`}
    </div>
  );
}
