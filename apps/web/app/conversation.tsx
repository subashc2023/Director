import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router";
import { api, ApiError, json } from "./api";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { NewChatMessage } from "./bindings/NewChatMessage";
import type { NewSession } from "./bindings/NewSession";
import type { NewSessionReply } from "./bindings/NewSessionReply";
import type { Session } from "./bindings/Session";
import type { SessionState } from "./bindings/SessionState";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import { Composer } from "./composer";
import { errorText } from "./load";
import { formatUsd } from "./money";
import { useWorkspace, type ChatView } from "./workspace";

/** How often a running turn is polled for new entries. */
const POLL_MS = 1000;

type ToolResult = Extract<ChatEntry, { kind: "tool_result" }>;
/** Never empty; its first entry is the user message (except in a page that starts mid-turn). */
type Turn = [ChatEntry, ...ChatEntry[]];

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

/**
 * One chat: a session's transcript, or (`initial` null) a draft whose model and tool switches
 * live here until the first message creates the session. Publishes its config to the shell for
 * the right sidebar. Mount it with `key` set to the session id, so each session starts clean.
 */
export function Conversation({ initial }: { initial: SessionState | null }) {
  const navigate = useNavigate();
  const { setView, refreshSessions, defaults } = useWorkspace();
  const [session, setSession] = useState<Session | null>(initial?.session ?? null);
  const [entries, setEntries] = useState(initial?.entries ?? []);
  const [running, setRunning] = useState(initial?.session.running ?? false);
  const [draftModel, setDraftModel] = useState<string | null>(null);
  const [draftDisabled, setDraftDisabled] = useState<string[]>([]);
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pollError, setPollError] = useState<string | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const lastId = useRef(0);
  const wasRunning = useRef(running);
  const end = useRef<HTMLDivElement>(null);
  const sessionId = session?.id ?? null;

  useEffect(() => {
    lastId.current = entries.at(-1)?.id ?? 0;
    end.current?.scrollIntoView({ block: "end" });
  }, [entries]);

  // While a turn runs, ask only for what's new. Each request starts after the previous one
  // finished, so a slow daemon is never hit with overlapping polls.
  useEffect(() => {
    if (!running || sessionId === null) {
      setStopping(false);
      return;
    }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const state = await api<SessionState>(`/sessions/${sessionId}?after=${lastId.current}`);
        if (cancelled) return;
        setEntries((current) => append(current, state.entries));
        setSession(state.session);
        setRunning(state.session.running);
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
  }, [running, sessionId]);

  // The chat list shows when each session was last updated and whether it is running.
  useEffect(() => {
    if (wasRunning.current && !running) refreshSessions();
    wasRunning.current = running;
  }, [running, refreshSessions]);

  const setConfig = useCallback(
    async (patch: { model?: string; disabledTools?: string[] }) => {
      setConfigError(null);
      if (sessionId === null) {
        if (patch.model !== undefined) setDraftModel(patch.model);
        if (patch.disabledTools !== undefined) setDraftDisabled(patch.disabledTools);
        return;
      }
      const update: SessionUpdate = {
        model: patch.model ?? null,
        disabled_tools: patch.disabledTools ?? null,
      };
      try {
        setSession(await api<Session>(`/sessions/${sessionId}`, json("PATCH", update)));
      } catch (cause) {
        setConfigError(errorText(cause));
      }
    },
    [sessionId],
  );
  const setModel = useCallback((model: string) => void setConfig({ model }), [setConfig]);
  const setDisabledTools = useCallback(
    (disabledTools: string[]) => void setConfig({ disabledTools }),
    [setConfig],
  );

  const defaultModel = defaults.status === "ready" ? defaults.data.model : null;
  const model = session === null ? (draftModel ?? defaultModel) : session.model;
  const disabledTools = session === null ? draftDisabled : session.disabled_tools;
  const view = useMemo<ChatView>(
    () => ({ session, model, disabledTools, running, configError, setModel, setDisabledTools }),
    [session, model, disabledTools, running, configError, setModel, setDisabledTools],
  );
  useEffect(() => setView(view), [view, setView]);
  useEffect(() => () => setView(null), [setView]);

  async function send() {
    if (text.trim() === "" || running || sending) return;
    setSending(true);
    setError(null);
    try {
      if (session === null) {
        const input: NewSession = { text, model: draftModel, disabled_tools: draftDisabled };
        const reply = await api<NewSessionReply>("/sessions", json("POST", input));
        refreshSessions();
        void navigate(`/chat/${reply.session.id}`);
        return;
      }
      const input: NewChatMessage = { text };
      const entry = await api<ChatEntry>(`/sessions/${session.id}/messages`, json("POST", input));
      setEntries((current) => append(current, [entry]));
      setText("");
      setRunning(true);
    } catch (cause) {
      setError(errorText(cause));
      // Another client's turn is running in this session; follow it.
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
    } finally {
      setSending(false);
    }
  }

  async function stop() {
    if (session === null) return;
    setStopping(true);
    try {
      await api<void>(`/sessions/${session.id}/stop`, json("POST", {}));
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

  const composer = (
    <Composer
      docked={session !== null}
      view={view}
      text={text}
      onText={setText}
      onSend={() => void send()}
      onStop={() => void stop()}
      sending={sending}
      stopping={stopping}
      error={error}
    />
  );

  // A draft has no transcript yet: the composer floats in the middle of the page.
  if (session === null) return <div className="chat chat-draft">{composer}</div>;

  return (
    <div className="chat">
      <div className="chat-scroll">
        <div className="chat-column transcript" role="log" aria-live="polite" aria-label="Conversation">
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
          {pollError && (
            <p role="alert" className="error">
              Lost touch with directord, retrying: {pollError}
            </p>
          )}
          <div ref={end} />
        </div>
      </div>
      {composer}
    </div>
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
