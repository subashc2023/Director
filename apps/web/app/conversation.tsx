import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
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
import type { ShowBranch } from "./bindings/ShowBranch";
import { Composer } from "./composer";
import { errorText } from "./load";
import { useWorkspace, type ChatView, type ConfigPatch, type ToolPolicies } from "./workspace";

/** How often a running turn is polled for new entries. */
const POLL_MS = 1000;
/** A draft's defaults, kept stable so the published view only changes when something does. */
const NONE: string[] = [];
const NO_POLICIES: ToolPolicies = {};

type ToolResult = Extract<ChatEntry, { kind: "tool_result" }>;
type UserEntry = Extract<ChatEntry, { kind: "user" }>;
type Reply = Extract<ChatEntry, { kind: "assistant" }>;
/** Never empty; its first entry is the user message (except in a page that starts mid-turn). */
type Turn = [ChatEntry, ...ChatEntry[]];
/** How long "Copied" shows after a copy. */
const COPIED_MS = 1500;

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
  /** An edit, retry or version switch is on its way to the daemon. */
  const [acting, setActing] = useState(false);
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
        hidden_toolsets: patch.hiddenToolsets ?? null,
        tool_policies: patch.toolPolicies ?? null,
      };
      // Left out keeps the level or limit; null sets the default.
      if (patch.effort !== undefined) update.effort = patch.effort;
      if (patch.maxOutputTokens !== undefined) update.max_output_tokens = patch.maxOutputTokens;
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
  // A session's null is a choice (the model's default), not a gap to fill from the draft.
  const effort = session !== null ? session.effort : (draft.effort ?? null);
  const maxOutputTokens = session !== null ? session.max_output_tokens : (draft.maxOutputTokens ?? null);
  const hiddenToolsets = session?.hidden_toolsets ?? draft.hiddenToolsets ?? NONE;
  const toolPolicies = session?.tool_policies ?? draft.toolPolicies ?? NO_POLICIES;
  const lastEntryId = entries.at(-1)?.id ?? 0;
  const view = useMemo<ChatView>(
    () => ({
      session,
      provider,
      model,
      effort,
      maxOutputTokens,
      hiddenToolsets,
      toolPolicies,
      running,
      lastEntryId,
      configError,
      setConfig: setConfigQuietly,
    }),
    [
      session,
      provider,
      model,
      effort,
      maxOutputTokens,
      hiddenToolsets,
      toolPolicies,
      running,
      lastEntryId,
      configError,
      setConfigQuietly,
    ],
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
          effort: draft.effort ?? null,
          max_output_tokens: draft.maxOutputTokens ?? null,
          hidden_toolsets: draft.hiddenToolsets ?? [],
          tool_policies: draft.toolPolicies ?? {},
        };
        const reply = await api<NewSessionReply>("/sessions", json("POST", input));
        refreshSessions();
        void navigate(`/chat/${reply.session.id}`);
        return;
      }
      const input: NewChatMessage = { text, version_of: null };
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

  /** Puts the branch of `entryId`, one of a message's versions, on screen. */
  async function showVersion(entryId: number) {
    if (session === null || acting) return;
    setActing(true);
    setError(null);
    try {
      const input: ShowBranch = { entry_id: entryId };
      const state = await api<SessionState>(`/sessions/${session.id}/branch`, json("POST", input));
      setEntries(state.entries);
      setSession(state.session);
      setRunning(state.session.running);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setActing(false);
    }
  }

  /**
   * Sends `text` as a new version of user message `versionOf` (an edit, or a retry with the same
   * text) and follows the branch it starts. Whether it was accepted.
   */
  async function sendVersion(versionOf: number, text: string): Promise<boolean> {
    if (session === null || running || acting) return false;
    setActing(true);
    setError(null);
    try {
      const input: NewChatMessage = { text, version_of: versionOf };
      await api<ChatEntry>(`/sessions/${session.id}/messages`, json("POST", input));
      // The transcript now ends on another branch, so it is loaded whole, not appended to.
      const state = await api<SessionState>(`/sessions/${session.id}`);
      setEntries(state.entries);
      setSession(state.session);
      setRunning(state.session.running);
      refreshSessions();
      return true;
    } catch (cause) {
      setError(errorText(cause));
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
      return false;
    } finally {
      setActing(false);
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
  // Why a message can't be edited, retried or switched to another version right now. An edit or
  // retry while a call waits for approval answers that call "not run", like a new message does.
  const busy = running || sending || acting ? "The Director is still answering." : null;
  const actions: MessageActions = {
    resendBlocked: busy,
    switchBlocked: busy ?? (awaiting === null ? null : "Allow or deny the waiting tool call first."),
    showVersion: (entryId) => void showVersion(entryId),
    sendVersion,
  };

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
          {turns.map((turn, index) => {
            const answering = running && index === turns.length - 1;
            return (
              <section key={turn[0].id} className="turn">
                {turn.map((entry) =>
                  entry.kind === "user" ? (
                    <UserMessage key={entry.id} entry={entry} actions={actions} />
                  ) : (
                    <EntryView
                      key={entry.id}
                      entry={entry}
                      results={results}
                      called={called}
                      running={answering}
                      approval={approval}
                    />
                  ),
                )}
                {!answering && <ReplyActions turn={turn} />}
              </section>
            );
          })}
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

/** What a user message's buttons do, and why they can't right now (null: they can). */
interface MessageActions {
  resendBlocked: string | null;
  switchBlocked: string | null;
  showVersion: (entryId: number) => void;
  sendVersion: (versionOf: number, text: string) => Promise<boolean>;
}

/** A user message with Copy, Edit and Retry, and arrows between its versions when it has several. */
function UserMessage({ entry, actions }: { entry: UserEntry; actions: MessageActions }) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(entry.text);
  const position = entry.versions.indexOf(entry.id);
  const previous = entry.versions[position - 1];
  const next = entry.versions[position + 1];
  const { resendBlocked, switchBlocked } = actions;

  async function sendEdit() {
    if (await actions.sendVersion(entry.id, draft)) setEditing(false);
  }

  if (editing) {
    return (
      <div className="msg user editing">
        <textarea
          aria-label="Edit message"
          value={draft}
          rows={Math.min(12, draft.split("\n").length + 1)}
          maxLength={20000}
          autoFocus
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") setEditing(false);
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              if (draft.trim() !== "" && resendBlocked === null) void sendEdit();
            }
          }}
        />
        <div className="msg-actions">
          <button type="button" onClick={() => setEditing(false)}>
            Cancel
          </button>
          <button
            type="button"
            className="primary"
            disabled={draft.trim() === "" || resendBlocked !== null}
            title={resendBlocked ?? undefined}
            onClick={() => void sendEdit()}
          >
            Send
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="user-message">
      <div className="msg user">{entry.text}</div>
      <div className="msg-actions">
        {entry.versions.length > 1 && (
          <span className="versions" title={switchBlocked ?? undefined}>
            <button
              type="button"
              aria-label="Previous version"
              disabled={previous === undefined || switchBlocked !== null}
              onClick={() => previous !== undefined && actions.showVersion(previous)}
            >
              ‹
            </button>
            <span aria-label={`Version ${position + 1} of ${entry.versions.length}`}>
              {position + 1} / {entry.versions.length}
            </span>
            <button
              type="button"
              aria-label="Next version"
              disabled={next === undefined || switchBlocked !== null}
              onClick={() => next !== undefined && actions.showVersion(next)}
            >
              ›
            </button>
          </span>
        )}
        <CopyButton text={entry.text} />
        <button
          type="button"
          disabled={resendBlocked !== null}
          title={resendBlocked ?? undefined}
          onClick={() => {
            setDraft(entry.text);
            setEditing(true);
          }}
        >
          Edit
        </button>
        <button
          type="button"
          disabled={resendBlocked !== null}
          title={resendBlocked ?? undefined}
          onClick={() => void actions.sendVersion(entry.id, entry.text)}
        >
          Retry
        </button>
      </div>
    </div>
  );
}

/**
 * The copy menu under the Director's reply to a turn. Copy: the reply's final answer (its last
 * text). Copy all: every step's thinking and text, in order.
 */
function ReplyActions({ turn }: { turn: Turn }) {
  const replies = turn.filter((entry): entry is Reply => entry.kind === "assistant");
  const answer = replies.findLast((reply) => reply.text !== null)?.text ?? null;
  const all = replies
    .flatMap((reply) => [reply.thinking === null ? null : `Thinking:\n${reply.thinking}`, reply.text])
    .filter((part): part is string => part !== null)
    .join("\n\n");
  if (all === "") return null;
  return (
    <div className="msg-actions reply-actions">
      <CopyMenu answer={answer} all={all} />
    </div>
  );
}

/** Copies to the clipboard and says how it went, for a moment. */
function useCopy(): ["idle" | "copied" | "failed", (text: string) => void] {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = setTimeout(() => setState("idle"), COPIED_MS);
    return () => clearTimeout(timer);
  }, [state]);
  const copy = (text: string) => {
    navigator.clipboard.writeText(text).then(
      () => setState("copied"),
      () => setState("failed"),
    );
  };
  return [state, copy];
}

const COPY_LABEL = { idle: "Copy", copied: "Copied", failed: "Copy failed" } as const;

function CopyButton({ text }: { text: string }) {
  const [state, copy] = useCopy();
  return (
    <button type="button" onClick={() => copy(text)}>
      {COPY_LABEL[state]}
    </button>
  );
}

/** A Copy button for `answer`, and a menu to choose between it and `all`. */
function CopyMenu({ answer, all }: { answer: string | null; all: string }) {
  const id = useId();
  const caret = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [state, copy] = useCopy();

  // The menu opens in the top layer, so it is placed under its button when it opens.
  useEffect(() => {
    const element = menu.current;
    if (element === null) return;
    const place = (event: Event) => {
      if ((event as ToggleEvent).newState !== "open" || caret.current === null) return;
      const box = caret.current.getBoundingClientRect();
      element.style.top = `${box.bottom + 4}px`;
      element.style.left = `${box.left}px`;
    };
    element.addEventListener("beforetoggle", place);
    return () => element.removeEventListener("beforetoggle", place);
  }, []);

  function choose(text: string) {
    menu.current?.hidePopover();
    copy(text);
  }

  return (
    <span className="split-button">
      <button
        type="button"
        disabled={answer === null}
        title={answer === null ? "This reply has no answer text" : undefined}
        onClick={() => answer !== null && copy(answer)}
      >
        {COPY_LABEL[state]}
      </button>
      <button type="button" ref={caret} popoverTarget={id} aria-label="Copy options">
        ▾
      </button>
      <div id={id} popover="auto" ref={menu} className="menu anchored" aria-label="Copy options">
        <button type="button" disabled={answer === null} onClick={() => answer !== null && choose(answer)}>
          Copy <span className="muted small">the final answer</span>
        </button>
        <button type="button" onClick={() => choose(all)}>
          Copy all <span className="muted small">with thinking</span>
        </button>
      </div>
    </span>
  );
}

function EntryView({
  entry,
  results,
  called,
  running,
  approval,
}: {
  entry: Exclude<ChatEntry, UserEntry>;
  results: Map<string, ToolResult>;
  called: Set<string>;
  running: boolean;
  approval: Approval | null;
}) {
  switch (entry.kind) {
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
          {entry.thinking !== null && (
            <details className="thinking">
              <summary className="muted">Thinking</summary>
              <div className="muted">{entry.thinking}</div>
            </details>
          )}
          {entry.text !== null && <div className="text">{entry.text}</div>}
          {entry.text === null && entry.tool_calls.length === 0 && entry.thinking === null && (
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
