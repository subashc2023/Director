import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router";
import { api, ApiError, json } from "./api";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { Decision } from "./bindings/Decision";
import type { NewChatMessage } from "./bindings/NewChatMessage";
import type { NewSession } from "./bindings/NewSession";
import type { NewSessionReply } from "./bindings/NewSessionReply";
import type { Session } from "./bindings/Session";
import type { SessionState } from "./bindings/SessionState";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import { Composer } from "./composer";
import { errorText } from "./load";
import { AUTO_ROUTE, useWorkspace, type ChatView, type ConfigPatch, type ToolPolicies } from "./workspace";

/** How often a running turn is polled for new entries. */
const POLL_MS = 1000;
/** A draft's defaults, kept stable so the published view only changes when something does. */
const NONE: string[] = [];
const NO_POLICIES: ToolPolicies = {};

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
 * One chat: a session's transcript, or (`initial` null) a draft whose config lives here until
 * the first message creates the session. Publishes its config to the shell for the right
 * sidebar. Mount it with `key` set to the session id, so each session starts clean.
 */
export function Conversation({ initial }: { initial: SessionState | null }) {
  const navigate = useNavigate();
  const { setView, refreshSessions, defaults } = useWorkspace();
  const [session, setSession] = useState<Session | null>(initial?.session ?? null);
  const [entries, setEntries] = useState(initial?.entries ?? []);
  const [running, setRunning] = useState(initial?.session.running ?? false);
  const [draft, setDraft] = useState<ConfigPatch>({});
  const [deciding, setDeciding] = useState(false);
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
    async (patch: ConfigPatch) => {
      setConfigError(null);
      if (sessionId === null) {
        setDraft((current) => ({
          ...current,
          ...patch,
          toolPolicies: { ...current.toolPolicies, ...patch.toolPolicies },
        }));
        return;
      }
      const update: SessionUpdate = {
        provider: patch.provider ?? null,
        model: patch.model ?? null,
        route: patch.route ?? null,
        hidden_toolsets: patch.hiddenToolsets ?? null,
        tool_policies: patch.toolPolicies ?? null,
      };
      try {
        setSession(await api<Session>(`/sessions/${sessionId}`, json("PATCH", update)));
      } catch (cause) {
        setConfigError(errorText(cause));
      }
    },
    [sessionId],
  );
  const setConfigQuietly = useCallback((patch: ConfigPatch) => void setConfig(patch), [setConfig]);

  const shown = defaults.status === "ready" ? defaults.data : null;
  const provider = session?.provider ?? draft.provider ?? shown?.provider ?? null;
  const model = session?.model ?? draft.model ?? shown?.model ?? null;
  const route = session?.route ?? draft.route ?? AUTO_ROUTE;
  const hiddenToolsets = session?.hidden_toolsets ?? draft.hiddenToolsets ?? NONE;
  const toolPolicies = session?.tool_policies ?? draft.toolPolicies ?? NO_POLICIES;
  const lastEntryId = entries.at(-1)?.id ?? 0;
  const view = useMemo<ChatView>(
    () => ({
      session,
      provider,
      model,
      route,
      hiddenToolsets,
      toolPolicies,
      running,
      lastEntryId,
      configError,
      setConfig: setConfigQuietly,
    }),
    [session, provider, model, route, hiddenToolsets, toolPolicies, running, lastEntryId, configError, setConfigQuietly],
  );
  useEffect(() => setView(view), [view, setView]);
  useEffect(() => () => setView(null), [setView]);

  /** Answers the call the turn stopped at; allowing it resumes the turn. */
  async function decide(callId: string, allow: boolean) {
    if (session === null || deciding) return;
    setDeciding(true);
    setError(null);
    try {
      const decision: Decision = { call_id: callId, allow };
      await api<void>(`/sessions/${session.id}/decision`, json("POST", decision));
      if (allow) {
        setSession({ ...session, awaiting_approval: null });
        setRunning(true);
      } else {
        // The denial's results are stored; no turn runs to bring them, so fetch them once.
        const state = await api<SessionState>(`/sessions/${session.id}?after=${lastId.current}`);
        setEntries((current) => append(current, state.entries));
        setSession(state.session);
      }
      refreshSessions();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setDeciding(false);
    }
  }

  async function send() {
    if (text.trim() === "" || running || sending) return;
    setSending(true);
    setError(null);
    try {
      if (session === null) {
        const input: NewSession = {
          text,
          provider: draft.provider ?? null,
          model: draft.model ?? null,
          route: draft.route ?? null,
          hidden_toolsets: draft.hiddenToolsets ?? [],
          tool_policies: draft.toolPolicies ?? {},
        };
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
  const awaiting = running ? null : (session?.awaiting_approval ?? null);
  const approval: Approval | null =
    awaiting === null ? null : { callId: awaiting, deciding, decide: (allow) => void decide(awaiting, allow) };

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
                  approval={approval}
                />
              ))}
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

/** The tool call a stopped turn waits on, and how to answer it. */
interface Approval {
  callId: string;
  deciding: boolean;
  decide: (allow: boolean) => void;
}

function EntryView({
  entry,
  results,
  called,
  running,
  approval,
}: {
  entry: ChatEntry;
  results: Map<string, ToolResult>;
  called: Set<string>;
  running: boolean;
  approval: Approval | null;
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
        <ToolRow name={entry.tool_name} args={null} result={entry} running={false} approval={null} callId={null} />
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
              callId={call.id}
              name={call.name}
              args={call.arguments}
              result={results.get(call.id) ?? null}
              running={running}
              approval={approval}
            />
          ))}
        </div>
      );
  }
}

function ToolRow({
  callId,
  name,
  args,
  result,
  running,
  approval,
}: {
  callId: string | null;
  name: string;
  args: string | null;
  result: ToolResult | null;
  running: boolean;
  approval: Approval | null;
}) {
  const asking = result === null && approval !== null && approval.callId === callId;
  let status: string;
  if (result !== null) status = result.is_error ? "error" : "ok";
  else if (asking) status = "needs your approval";
  // A later call of the same reply waits for the one being asked about.
  else if (approval !== null) status = "waiting";
  else status = running ? "running…" : "no result";
  return (
    <details className={result?.is_error ? "call failed" : asking ? "call asking" : "call"} open={asking || undefined}>
      <summary>
        <code>{name}</code> <span className="muted">{status}</span>
      </summary>
      {asking && (
        <div className="approve">
          <button type="button" className="primary" disabled={approval.deciding} onClick={() => approval.decide(true)}>
            Allow
          </button>
          <button type="button" disabled={approval.deciding} onClick={() => approval.decide(false)}>
            Deny
          </button>
        </div>
      )}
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
