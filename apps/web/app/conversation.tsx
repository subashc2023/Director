import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type HTMLAttributes,
  type ReactNode,
} from "react";
import { Link, useNavigate } from "react-router";
import { api, ApiError, json } from "./api";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { CompactRequest } from "./bindings/CompactRequest";
import type { ContextSnapshot } from "./bindings/ContextSnapshot";
import type { Decision } from "./bindings/Decision";
import type { DirectorUpdate } from "./bindings/DirectorUpdate";
import type { LiveUpdate } from "./bindings/LiveUpdate";
import type { NewChatMessage } from "./bindings/NewChatMessage";
import type { NewSession } from "./bindings/NewSession";
import type { NewSessionReply } from "./bindings/NewSessionReply";
import type { Paused } from "./bindings/Paused";
import type { QueuedMessage } from "./bindings/QueuedMessage";
import type { RunAnyway } from "./bindings/RunAnyway";
import type { SendReply } from "./bindings/SendReply";
import type { Session } from "./bindings/Session";
import type { SessionState } from "./bindings/SessionState";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import type { ShowBranch } from "./bindings/ShowBranch";
import type { ToolReview } from "./bindings/ToolReview";
import type { Verdict } from "./bindings/Verdict";
import { Composer } from "./composer";
import { compactTokens, formatDuration } from "./format";
import { errorText } from "./load";
import { MessageRail } from "./message-rail";
import { formatUsd } from "./money";
import { useShell, type ChatView, type ConfigPatch, type ToolPolicies } from "./shell-state";
import { HARNESS_LABELS, harnessOf } from "./harnesses";

/** How long after a refused events stream a new one opens, while the turn runs. */
const RECONNECT_MS = 1000;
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
/** A screen with no mouse. The same query hides the buttons under messages in app.css. */
const TOUCH_SCREEN = "(hover: none) and (pointer: coarse)";
/** How long a touch stays on a message, without moving, to open its actions. */
const HOLD_MS = 500;
/** How far (px) a touch can drift and still count as holding still rather than scrolling. */
const HOLD_SLOP = 10;

/** The model call in flight, as far as it has streamed in (from the events stream). */
interface LiveCall {
  call: number;
  thinking: string;
  text: string;
  /** The reply's entry once stored: the live copy shows until the entries include it. */
  entry: number | null;
  /** The turn waits for a free slot (its team's or the server's) before its first call. */
  waiting: boolean;
}

/** `entries` plus the `incoming` ones that are newer than its last. Ids only ever grow. */
function append(entries: ChatEntry[], incoming: ChatEntry[]): ChatEntry[] {
  const last = entries.at(-1)?.id ?? 0;
  const fresh = incoming.filter((entry) => entry.id > last);
  return fresh.length === 0 ? entries : [...entries, ...fresh];
}

/** An events stream event's data. Unchecked, as in `api`: T comes from bindings/. */
function parsed<T>(event: MessageEvent<string>): T {
  return JSON.parse(event.data) as T;
}

/** Every agent below session `id`: those it hired, and theirs. */
function below(sessions: Session[], id: number): Session[] {
  return sessions.filter((s) => s.parent_id === id).flatMap((child) => [child, ...below(sessions, child.id)]);
}

/** Why a paused agent waits, above its composer. */
const PAUSED: Record<Paused, string> = {
  stopped: "Paused: you stopped it. A message resumes it.",
  unattended: "Paused after 100 turns on its own. A message resumes it.",
  budget: "Paused: its budget ran short. Raise it in Config, then send a message.",
};

/**
 * `PAUSED`, except that a chat with the Director (one nobody hired) has an allowance, which your
 * next message renews (budget.rs).
 */
function pausedNote(paused: Paused, session: Session | null): string {
  if (paused !== "budget" || session === null || session.parent_id !== null || session.budget === null) {
    return PAUSED[paused];
  }
  return `Paused at its ${formatUsd(session.budget)} allowance for your message. A message resumes it.`;
}

/**
 * The toolsets that reach past the chat, which a No memory chat never has: other chats, the
 * team's wiki and the Director's notes (tools.rs `MEMORY_TOOLSETS`).
 */
const MEMORY = ["history", "notes", "wiki"];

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
  const { setView, refreshSessions, defaults, models, sessions, teams, director } = useShell();
  const [session, setSession] = useState<Session | null>(initial?.session ?? null);
  const [entries, setEntries] = useState(initial?.entries ?? []);
  /** Whether the last whole load left older entries out (`SessionState.has_older`). */
  const [hasOlder, setHasOlder] = useState(initial?.has_older ?? false);
  const [running, setRunning] = useState(initial?.session.running ?? false);
  /** The sentinel's review of the call waiting for approval, when its review left it to the user. */
  const [awaitingReview, setAwaitingReview] = useState(initial?.awaiting_review ?? null);
  /** Messages sent while the turn ran, waiting for its next step (or for the next message). */
  const [queued, setQueued] = useState<QueuedMessage[]>(initial?.queued ?? []);
  const [draft, setDraft] = useState<ConfigPatch>({});
  const [deciding, setDeciding] = useState(false);
  /** An edit, retry or version switch is on its way to the daemon. */
  const [acting, setActing] = useState(false);
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Why the events stream is down, while it is. */
  const [streamError, setStreamError] = useState<string | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  /** The finished turn whose reply's actions are open in a sheet: its first entry's id. */
  const [replySheet, setReplySheet] = useState<number | null>(null);
  const [live, setLive] = useState<LiveCall | null>(null);
  /** Counts the events streams opened again after one was refused, to open the next. */
  const [reconnects, setReconnects] = useState(0);
  const lastId = useRef(0);
  const wasRunning = useRef(running);
  const end = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const sessionId = session?.id ?? null;
  /** A draft's No memory switch, off: its chat starts without past chats or the wiki. */
  const [draftMemory, setDraftMemory] = useState(true);
  // A chat with the Director (one nobody hired), or a draft of one, has the Director's tool
  // settings; a hire has its own copy.
  const sharedTools = session === null || (session.role !== null && session.parent_id === null);
  const memory = session?.memory ?? draftMemory;
  const saveDirector = director.save;

  // The open chat as the list has it, which is fresher than this page for a turn an agent's
  // message starts, and for a pause made from a chat above it.
  const listedSession =
    sessions.status === "ready" && sessionId !== null ? sessions.data.find((s) => s.id === sessionId) : undefined;
  const listedRunning = listedSession?.running ?? false;
  useEffect(() => {
    if (listedRunning) setRunning(true);
  }, [listedRunning]);
  const agents = sessions.status === "ready" && sessionId !== null ? below(sessions.data, sessionId) : [];
  const agentsWorking = agents.some((agent) => agent.running);
  const paused = listedSession?.paused ?? session?.paused ?? null;
  const timer = listedSession !== undefined ? listedSession.timer : (session?.timer ?? null);
  const jobs = listedSession !== undefined ? listedSession.jobs : (session?.jobs ?? []);

  useEffect(() => {
    lastId.current = entries.at(-1)?.id ?? 0;
    end.current?.scrollIntoView({ block: "end" });
  }, [entries]);
  useEffect(() => {
    if (live !== null) end.current?.scrollIntoView({ block: "end" });
  }, [live]);
  // When the scroll area changes height (the message box growing as you type, the window
  // resizing), the end of the transcript stays in view if it was. What happens inside the
  // transcript doesn't resize the area, so opening a tool call or thinking never scrolls.
  const hasTranscript = session !== null;
  useEffect(() => {
    const area = scroller.current;
    const marker = end.current;
    if (area === null || marker === null) return;
    let height = area.clientHeight;
    const observer = new ResizeObserver(() => {
      // Growing never hides the end. Shrinking happens at the bottom edge and leaves the scroll
      // position alone, so the end's distance from the top hasn't moved: it was in view if that
      // distance fit the old height. A pixel of slack, since positions are fractional on scaled
      // displays.
      const fromTop = marker.getBoundingClientRect().bottom - area.getBoundingClientRect().top;
      if (fromTop <= height + 1) marker.scrollIntoView({ block: "end" });
      height = area.clientHeight;
    });
    observer.observe(area);
    return () => observer.disconnect();
  }, [hasTranscript]);

  // While a turn runs, follow the session's events: a `state` whenever the session changes (its
  // new entries, the queue, the title), and a `live` update as the call in flight streams. The
  // daemon sends a stored reply's entry before the next call replaces its live copy. The stream
  // ends with the turn, and EventSource reconnects by itself from the newest entry it was sent,
  // as it does after a `renew`: the daemon ends every stream after a while, so a sign-out ends it.
  useEffect(() => {
    if (!running || sessionId === null) {
      setStopping(false);
      setLive(null);
      return;
    }
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let current: LiveCall | null = null;
    let renewing = false;
    const source = new EventSource(`/api/sessions/${sessionId}/events?after=${lastId.current}`);
    source.addEventListener("renew", () => {
      renewing = true;
    });
    const apply = (state: SessionState) => {
      setEntries((entries) => append(entries, state.entries));
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setStreamError(null);
      if (!state.session.running) {
        source.close();
        setRunning(false);
      }
    };
    source.addEventListener("state", (event: MessageEvent<string>) => apply(parsed<SessionState>(event)));
    source.addEventListener("live", (event: MessageEvent<string>) => {
      const update = parsed<LiveUpdate>(event);
      const before = update.reset || current === null ? { thinking: "", text: "" } : current;
      current = {
        call: update.call,
        thinking: before.thinking + update.thinking,
        text: before.text + update.text,
        entry: update.entry,
        waiting: update.waiting,
      };
      setLive(current);
      setStreamError(null);
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED) {
        if (!renewing) setStreamError("the connection dropped");
        renewing = false;
        return;
      }
      // Refused rather than dropped: signed out, the session gone, or a proxy whose daemon is
      // down, none of which EventSource retries. A plain request says which (a 401 goes to sign
      // in), and a new stream follows a second later while the turn still runs.
      api<SessionState>(`/sessions/${sessionId}?after=${lastId.current}`).then(
        (state) => {
          if (!cancelled) apply(state);
        },
        (cause: unknown) => {
          if (!cancelled) setStreamError(errorText(cause));
        },
      ).finally(() => {
        if (!cancelled) retry = setTimeout(() => setReconnects((n) => n + 1), RECONNECT_MS);
      });
    };
    return () => {
      cancelled = true;
      clearTimeout(retry);
      source.close();
    };
  }, [running, sessionId, reconnects]);

  // The chat list shows when each session was last updated and whether it is running.
  useEffect(() => {
    if (wasRunning.current && !running) refreshSessions();
    wasRunning.current = running;
  }, [running, refreshSessions]);

  const setConfig = useCallback(
    async (change: ConfigPatch) => {
      setConfigError(null);
      // The Director's tool settings are saved as the Director's, for every chat with it; a draft
      // keeps none of its own.
      const { hiddenToolsets: hidden, toolPolicies: policies, ...rest } = change;
      const patch: ConfigPatch = sharedTools ? rest : change;
      if (sharedTools && (hidden !== undefined || policies !== undefined)) {
        const update: DirectorUpdate = {};
        if (hidden !== undefined) update.hidden_toolsets = hidden;
        if (policies !== undefined) update.tool_policies = policies;
        saveDirector(update);
      }
      if (sessionId === null) {
        setDraft((current) => ({
          ...current,
          // Another machine's folders mean nothing here, as on the daemon.
          ...(patch.machineId !== undefined && patch.machineId !== (current.machineId ?? null) ? { folders: [] } : {}),
          ...patch,
        }));
        return;
      }
      const update: SessionUpdate = {
        provider: patch.provider ?? null,
        model: patch.model ?? null,
        hidden_toolsets: patch.hiddenToolsets ?? null,
        tool_policies: patch.toolPolicies ?? null,
      };
      // Left out keeps the level, limit, folders or model machine; null sets the default.
      if (patch.modelMachineId !== undefined) update.model_machine_id = patch.modelMachineId;
      if (patch.effort !== undefined) update.effort = patch.effort;
      if (patch.maxOutputTokens !== undefined) update.max_output_tokens = patch.maxOutputTokens;
      if (patch.folders !== undefined) update.folders = patch.folders;
      if (patch.machineId !== undefined) update.machine_id = patch.machineId;
      if (patch.teamId !== undefined) update.team_id = patch.teamId;
      if (patch.budget !== undefined) update.budget = patch.budget;
      if (Object.values(update).every((value) => value === null || value === undefined)) return;
      try {
        setSession(await api<Session>(`/sessions/${sessionId}`, json("PATCH", update)));
      } catch (cause) {
        setConfigError(errorText(cause));
      }
    },
    [sessionId, sharedTools, saveDirector],
  );
  const setConfigQuietly = useCallback((patch: ConfigPatch) => void setConfig(patch), [setConfig]);
  const compact = useCallback(() => {
    if (sessionId === null) return;
    setError(null);
    const request: CompactRequest = { focus: null };
    api<void>(`/sessions/${sessionId}/compact`, json("POST", request)).then(
      () => setRunning(true),
      (cause: unknown) => {
        setError(errorText(cause));
        // A turn is already running in this session; follow it.
        if (cause instanceof ApiError && cause.status === 409) setRunning(true);
      },
    );
  }, [sessionId]);

  const shown = defaults.status === "ready" ? defaults.data : null;
  const provider = session?.provider ?? draft.provider ?? shown?.provider ?? null;
  const model = session?.model ?? draft.model ?? shown?.model ?? null;
  const modelMachineId = session !== null ? session.model_machine_id : (draft.modelMachineId ?? null);
  // A session's null is a choice (the model's default), not a gap to fill from the draft.
  const effort = session !== null ? session.effort : (draft.effort ?? null);
  const shared = director.settings.status === "ready" ? director.settings.data : null;
  const hiddenToolsets = sharedTools ? (shared?.hidden_toolsets ?? NONE) : (session?.hidden_toolsets ?? NONE);
  const toolPolicies = sharedTools ? (shared?.tool_policies ?? NO_POLICIES) : (session?.tool_policies ?? NO_POLICIES);
  const lockedToolsets = memory ? NONE : MEMORY;
  const folders = session?.folders ?? draft.folders ?? NONE;
  const machineId = session !== null ? session.machine_id : (draft.machineId ?? null);
  // A draft starts in the team of the chat used last (the list is newest first), if the account
  // may still use it, else in its personal team (listed first).
  const usable = teams.status === "ready" ? teams.data : null;
  const newest = sessions.status === "ready" ? sessions.data[0]?.team_id : undefined;
  const fallback = usable === null ? null : (usable.find((team) => team.id === newest) ?? usable[0] ?? null)?.id ?? null;
  const teamId = session !== null ? session.team_id : (draft.teamId ?? fallback);
  const lastEntryId = entries.at(-1)?.id ?? 0;
  const view = useMemo<ChatView>(
    () => ({
      session,
      provider,
      model,
      modelMachineId,
      effort,
      hiddenToolsets,
      toolPolicies,
      sharedTools,
      lockedToolsets,
      folders,
      machineId,
      teamId,
      running,
      lastEntryId,
      configError,
      setConfig: setConfigQuietly,
      compact,
    }),
    [
      session,
      provider,
      model,
      modelMachineId,
      effort,
      hiddenToolsets,
      toolPolicies,
      sharedTools,
      lockedToolsets,
      folders,
      machineId,
      teamId,
      running,
      lastEntryId,
      configError,
      setConfigQuietly,
      compact,
    ],
  );
  useEffect(() => setView(view), [view, setView]);
  useEffect(() => () => setView(null), [setView]);
  // Kept stable while the entries don't change, so the rail doesn't re-measure for no reason.
  const userMessages = useMemo(() => entries.filter((entry): entry is UserEntry => entry.kind === "user"), [entries]);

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
        setAwaitingReview(null);
        setRunning(true);
      } else {
        // The denial's results are stored; no turn runs to bring them, so fetch them once.
        const state = await api<SessionState>(`/sessions/${session.id}?after=${lastId.current}`);
        setEntries((current) => append(current, state.entries));
        setSession(state.session);
        setAwaitingReview(state.awaiting_review);
        setQueued(state.queued);
      }
      refreshSessions();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setDeciding(false);
    }
  }

  /** Sends the message box's text; while a turn runs, the daemon queues it for the turn. */
  async function send() {
    if (text.trim() === "" || sending) return;
    setSending(true);
    setError(null);
    try {
      if (session === null) {
        // A model picked on the draft brought its limit; the default model's comes from its
        // provider's list (the open chat's, so loaded by now unless it failed).
        const listed = models.status === "ready" ? models.data.models.find((m) => m.id === model) : undefined;
        const input: NewSession = {
          text,
          provider: draft.provider ?? null,
          model: draft.model ?? null,
          model_machine_id: draft.modelMachineId ?? null,
          effort: draft.effort ?? null,
          max_output_tokens: draft.maxOutputTokens ?? listed?.max_output_tokens ?? null,
          memory: draftMemory,
          folders: draft.folders ?? [],
          machine_id: draft.machineId ?? null,
          team_id: teamId,
        };
        const reply = await api<NewSessionReply>("/sessions", json("POST", input));
        refreshSessions();
        void navigate(`/chat/${reply.session.id}`);
        return;
      }
      const input: NewChatMessage = { text, version_of: null };
      const reply = await api<SendReply>(`/sessions/${session.id}/messages`, json("POST", input));
      setText("");
      if (reply.kind === "queued") {
        setQueued((current) => [...current, reply.message]);
      } else {
        setEntries((current) => append(current, [reply.entry]));
        // Any messages left queued were stored ahead of it: the events stream brings them.
        setQueued([]);
        setRunning(true);
      }
    } catch (cause) {
      setError(errorText(cause));
      // Another client's turn is running in this session; follow it.
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
    } finally {
      setSending(false);
    }
  }

  /** Cancels the chat's timer; the session list shows it gone. */
  async function cancelTimer() {
    if (session === null) return;
    setError(null);
    try {
      await api<void>(`/sessions/${session.id}/timer`, { method: "DELETE" });
    } catch (cause) {
      setError(errorText(cause));
    }
  }

  /** Stops background command `job`; its end then comes as a message. One that ended meanwhile is 404. */
  async function stopJob(job: number) {
    if (session === null) return;
    setError(null);
    try {
      await api<void>(`/sessions/${session.id}/jobs/${job}/stop`, { method: "POST" });
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.status === 404)) setError(errorText(cause));
    }
  }

  /** Takes queued message `id` back; one its turn already took is just dropped from the list. */
  async function unqueue(id: number) {
    if (session === null) return;
    setError(null);
    try {
      await api<void>(`/sessions/${session.id}/queue/${id}`, { method: "DELETE" });
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.status === 404)) {
        setError(errorText(cause));
        return;
      }
    }
    setQueued((current) => current.filter((message) => message.id !== id));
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
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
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
      await api<SendReply>(`/sessions/${session.id}/messages`, json("POST", input));
      // The transcript now ends on another branch, so it is loaded whole, not appended to.
      const state = await api<SessionState>(`/sessions/${session.id}`);
      setEntries(state.entries);
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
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

  /**
   * Run anyway on the sentinel reviewer's denial of call `callId`: the daemon asks the model to
   * make the call again, which then runs once, and starts that turn.
   */
  async function runAnyway(callId: string) {
    if (session === null || running || acting) return;
    setActing(true);
    setError(null);
    try {
      const input: RunAnyway = { call_id: callId };
      await api<ChatEntry>(`/sessions/${session.id}/run-anyway`, json("POST", input));
      // Loaded whole: the denial's row now shows Run anyway as chosen.
      const state = await api<SessionState>(`/sessions/${session.id}`);
      setEntries(state.entries);
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setRunning(state.session.running);
      refreshSessions();
    } catch (cause) {
      setError(errorText(cause));
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
    } finally {
      setActing(false);
    }
  }

  /** Stops the turn, and on an agent every agent below it, pausing them all (`Stop all`). */
  async function stop() {
    if (session === null) return;
    setStopping(true);
    try {
      await api<void>(`/sessions/${session.id}/stop`, json("POST", {}));
      // Only its agents ran: no turn of this page's ends to clear it.
      if (!running) setStopping(false);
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
  const awaiting = running ? null : (session?.awaiting_approval ?? null);
  const approval: Approval | null =
    awaiting === null
      ? null
      : { callId: awaiting, review: awaitingReview, deciding, decide: (allow) => void decide(awaiting, allow) };
  // Why a message can't be edited, retried or switched to another version right now. An edit or
  // retry while a call waits for approval answers that call "not run", like a new message does.
  const busy = running || sending || acting ? "Still answering." : null;
  // A harness's CLI keeps its own history: nothing here to edit, retry or branch.
  const harness = harnessOf(session?.provider);
  const kept = harness === undefined ? null : `${HARNESS_LABELS[harness]} keeps its own history.`;
  // Run anyway starts a turn with a message of its own, so it waits like a new message.
  const rerun: Rerun = { blocked: busy, run: (callId) => void runAnyway(callId) };
  const actions: MessageActions = {
    resendBlocked: kept ?? busy,
    switchBlocked: kept ?? busy ?? (awaiting === null ? null : "Allow or deny the waiting tool call first."),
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
      queued={queued}
      onUnqueue={(id) => void unqueue(id)}
      sending={sending}
      stopping={stopping}
      error={error}
      stopLabel={agents.length > 0 ? "Stop all" : "Stop"}
      agentsWorking={agentsWorking}
      note={paused === null ? null : pausedNote(paused, listedSession ?? session)}
      timer={timer}
      onCancelTimer={() => void cancelTimer()}
      jobs={jobs}
      onStopJob={(job) => void stopJob(job)}
    />
  );

  // A draft has no transcript yet: the composer floats in the middle of the page, with the No
  // memory switch under it. Every chat is a chat with the Director; No memory is its own.
  if (session === null) {
    return (
      <div className="chat chat-draft">
        {composer}
        <div className="draft-kind">
          <label className="switch" title="Without past chats or the wiki">
            <input
              type="checkbox"
              role="switch"
              checked={!draftMemory}
              onChange={(event) => setDraftMemory(!event.target.checked)}
            />
            <span className="track" aria-hidden="true" />
            <span className="switch-label">No memory</span>
          </label>
        </div>
      </div>
    );
  }

  return (
    <div className="chat">
      <div className="chat-main">
        <MessageRail messages={userMessages} scroller={scroller} />
        <div ref={scroller} className="chat-scroll">
          <div className="chat-column transcript" role="log" aria-live="polite" aria-label="Conversation">
            {hasOlder && <p className="muted small">Older entries aren't shown: this chat has more than 500.</p>}
            {turns.map((turn, index) => {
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
                      <UserMessage entry={first} actions={actions} />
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
                        <ReplyActions
                          turn={turn}
                          sheet={replySheet === id}
                          onSheetClose={() => setReplySheet(null)}
                        />
                      )}
                    </div>
                  )}
                </section>
              );
            })}
            {streamError && (
              <p role="alert" className="error">
                Lost touch with directord, retrying: {streamError}
              </p>
            )}
            <div ref={end} />
          </div>
        </div>
      </div>
      {composer}
    </div>
  );
}

/** The tool call a stopped turn waits on, and how to answer it. */
interface Approval {
  callId: string;
  /** The sentinel's review, when that is what left the call to the user. */
  review: ToolReview | null;
  deciding: boolean;
  decide: (allow: boolean) => void;
}

/** Run anyway on a call the sentinel's reviewer denied, and why it can't right now (null: it can). */
interface Rerun {
  blocked: string | null;
  run: (callId: string) => void;
}

/** What a user message's buttons do, and why they can't right now (null: they can). */
interface MessageActions {
  resendBlocked: string | null;
  switchBlocked: string | null;
  showVersion: (entryId: number) => void;
  sendVersion: (versionOf: number, text: string) => Promise<boolean>;
}

/**
 * A user message with Copy, Edit and Retry, and arrows between its versions when it has several.
 * On a touch screen, holding the message opens Copy, Edit and Retry in a sheet instead.
 */
function UserMessage({ entry, actions }: { entry: UserEntry; actions: MessageActions }) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(entry.text);
  const [sheet, setSheet] = useState(false);
  const hold = useHold(() => setSheet(true));
  const position = entry.versions.indexOf(entry.id);
  const previous = entry.versions[position - 1];
  const next = entry.versions[position + 1];
  const { resendBlocked, switchBlocked } = actions;

  async function sendEdit() {
    if (await actions.sendVersion(entry.id, draft)) setEditing(false);
  }

  function edit() {
    setDraft(entry.text);
    setEditing(true);
  }

  function retry() {
    void actions.sendVersion(entry.id, entry.text);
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
      <div className="msg user" {...hold}>
        {entry.text}
      </div>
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
          className="icon-button"
          aria-label="Edit"
          disabled={resendBlocked !== null}
          title={resendBlocked ?? "Edit"}
          onClick={edit}
        >
          <Icon name="edit" />
        </button>
        <button
          type="button"
          className="icon-button"
          aria-label="Retry"
          disabled={resendBlocked !== null}
          title={resendBlocked ?? "Retry"}
          onClick={retry}
        >
          <Icon name="retry" />
        </button>
      </div>
      {sheet && (
        <ActionSheet label="Message actions" text={entry.text} onClose={() => setSheet(false)}>
          <SheetCopy text={entry.text} onCopied={() => setSheet(false)}>
            Copy
          </SheetCopy>
          <button
            type="button"
            disabled={resendBlocked !== null}
            onClick={() => {
              setSheet(false);
              edit();
            }}
          >
            <Icon name="edit" />
            Edit
          </button>
          <button
            type="button"
            disabled={resendBlocked !== null}
            onClick={() => {
              setSheet(false);
              retry();
            }}
          >
            <Icon name="retry" />
            Retry
          </button>
          {resendBlocked !== null && <p className="muted small">{resendBlocked}</p>}
        </ActionSheet>
      )}
    </div>
  );
}

/**
 * The copy menu under the Director's reply to a turn. Copy: the reply's final answer (its last
 * text). Copy all: every step's thinking and text, in order. The same two in a sheet while `sheet`
 * (a touch screen, where holding the reply's text opens it).
 */
function ReplyActions({ turn, sheet, onSheetClose }: { turn: Turn; sheet: boolean; onSheetClose: () => void }) {
  const replies = turn.filter((entry): entry is Reply => entry.kind === "assistant");
  const answer = replies.findLast((reply) => reply.text !== null)?.text ?? null;
  const all = replies
    .flatMap((reply) => [reply.thinking === null ? null : `Thinking:\n${reply.thinking}`, reply.text])
    .filter((part): part is string => part !== null)
    .join("\n\n");
  if (all === "") return null;
  return (
    <>
      <div className="msg-actions reply-actions">
        <CopyMenu answer={answer} all={all} />
      </div>
      {/* Outside the row: the row is hidden on a touch screen until something in it has focus. */}
      {sheet && (
        <ActionSheet label="Reply actions" text={all} onClose={onSheetClose}>
          <SheetCopy text={answer} onCopied={onSheetClose}>
            Copy{" "}
            <span className="muted small">{answer === null ? "this reply has no answer text" : "the final answer"}</span>
          </SheetCopy>
          <SheetCopy text={all} onCopied={onSheetClose}>
            Copy all <span className="muted small">with thinking</span>
          </SheetCopy>
        </ActionSheet>
      )}
    </>
  );
}

/** Copies to the clipboard and says how it went, for a moment. `copy` resolves to whether it worked. */
function useCopy(): ["idle" | "copied" | "failed", (text: string) => Promise<boolean>] {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = setTimeout(() => setState("idle"), COPIED_MS);
    return () => clearTimeout(timer);
  }, [state]);
  const copy = (text: string) =>
    navigator.clipboard.writeText(text).then(
      () => {
        setState("copied");
        return true;
      },
      () => {
        setState("failed");
        return false;
      },
    );
  return [state, copy];
}

/**
 * Pointer handlers that call `onHold` once a touch has stayed on the element, still, for HOLD_MS.
 * Only on a touch screen: with a mouse, the buttons under a message do the same. app.css turns the
 * browser's own long press (selecting text, the callout) off on the elements these go on.
 */
function useHold(onHold: (() => void) | null): HTMLAttributes<HTMLElement> {
  const press = useRef<{ x: number; y: number; timer: number } | null>(null);
  const cancel = useCallback(() => {
    if (press.current === null) return;
    clearTimeout(press.current.timer);
    press.current = null;
  }, []);
  // A message that leaves the page mid-press doesn't open its sheet afterwards.
  useEffect(() => cancel, [cancel]);
  if (onHold === null) return {};
  return {
    onPointerDown: (event) => {
      if (event.pointerType !== "touch" || !event.isPrimary || !matchMedia(TOUCH_SCREEN).matches) return;
      cancel();
      const timer = window.setTimeout(() => {
        press.current = null;
        onHold();
      }, HOLD_MS);
      press.current = { x: event.clientX, y: event.clientY, timer };
    },
    onPointerMove: (event) => {
      const start = press.current;
      if (start !== null && Math.hypot(event.clientX - start.x, event.clientY - start.y) > HOLD_SLOP) cancel();
    },
    onPointerUp: cancel,
    // The browser took the touch over: a scroll or a pinch.
    onPointerCancel: cancel,
    // Android's own long-press menu.
    onContextMenu: (event) => {
      if (matchMedia(TOUCH_SCREEN).matches) event.preventDefault();
    },
  };
}

/**
 * A message's actions on a touch screen, opened by holding the message: a native <dialog> along
 * the bottom of the screen, shown with showModal(), so the page behind is inert and Esc, Back or a
 * tap on the backdrop closes it. Holding a message no longer selects its text, so the text shows
 * at the top of the sheet, where it can be selected. Mounted only while open.
 *
 * Esc, Back and the backdrop call `onClose` themselves, which unmounts the sheet at once. The
 * dialog's close event can come most of a second after it closes (Chromium), and a hold in that
 * gap would find its sheet still mounted, so it wouldn't open again.
 */
function ActionSheet({
  label,
  text,
  onClose,
  children,
}: {
  label: string;
  text: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const element = dialog.current;
    if (element !== null && !element.open) element.showModal();
  }, []);

  return (
    <dialog
      ref={dialog}
      className="sheet"
      aria-label={label}
      onCancel={onClose}
      onClose={onClose}
      onClick={(event) => {
        // The content fills the dialog, so a click on the dialog itself is on the backdrop.
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="sheet-text">{text}</div>
      <div className="sheet-actions">{children}</div>
    </dialog>
  );
}

/** A sheet's Copy: closes the sheet once copied, and says so when copying failed. `text` null: off. */
function SheetCopy({ text, onCopied, children }: { text: string | null; onCopied: () => void; children: ReactNode }) {
  const [state, copy] = useCopy();
  return (
    <button
      type="button"
      disabled={text === null}
      onClick={() => text !== null && void copy(text).then((copied) => copied && onCopied())}
    >
      <Icon name="copy" />
      {state === "failed" ? "Copy failed" : children}
    </button>
  );
}

const COPY_LABEL = { idle: "Copy", copied: "Copied", failed: "Copy failed" } as const;

/** The copy icon, a check once copied, and a word when it failed. */
function CopyFace({ state }: { state: "idle" | "copied" | "failed" }) {
  return (
    <>
      <Icon name={state === "copied" ? "check" : "copy"} />
      {state === "failed" && <span>Failed</span>}
    </>
  );
}

function CopyButton({ text }: { text: string }) {
  const [state, copy] = useCopy();
  return (
    <button
      type="button"
      className="icon-button"
      aria-label={COPY_LABEL[state]}
      title={COPY_LABEL[state]}
      onClick={() => copy(text)}
    >
      <CopyFace state={state} />
    </button>
  );
}

/**
 * Lines drawn in the text colour, 16px: two squares, a pen, a circling arrow, a check, a chevron,
 * a wrench (a tool call) and an arrow turning right (its result).
 */
const ICON_PATHS = {
  copy: (
    <>
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1" />
    </>
  ),
  edit: (
    <>
      <path d="M12 20h9" />
      <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" />
    </>
  ),
  retry: (
    <>
      <path d="M21 12a9 9 0 1 1-2.64-6.36L21 8" />
      <path d="M21 3v5h-5" />
    </>
  ),
  check: <path d="M20 6 9 17l-5-5" />,
  chevron: <path d="m6 9 6 6 6-6" />,
  shield: <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />,
  tool: (
    <path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" />
  ),
  result: (
    <>
      <path d="m15 10 5 5-5 5" />
      <path d="M4 4v7a4 4 0 0 0 4 4h12" />
    </>
  ),
} as const;

function Icon({ name }: { name: keyof typeof ICON_PATHS }) {
  return (
    <svg
      className="icon"
      viewBox="0 0 24 24"
      width="16"
      height="16"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {ICON_PATHS[name]}
    </svg>
  );
}

/**
 * A reply as it streams in, until it is stored. Its thinking is the newest, so it is open. Busy,
 * so a screen reader waits for the whole.
 */
function LiveReply({ live }: { live: LiveCall }) {
  return (
    <div className="msg assistant streaming" aria-busy="true">
      {live.thinking !== "" && (
        <details className="thinking" open>
          <summary className="muted">
            <span className="glow">Thinking</span>
          </summary>
          <div className="muted">{live.thinking}</div>
        </details>
      )}
      {live.text !== "" && <div className="text">{live.text}</div>}
    </div>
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
    void copy(text);
  }

  return (
    <span className="split-button">
      <button
        type="button"
        className="icon-button"
        aria-label={COPY_LABEL[state]}
        disabled={answer === null}
        title={answer === null ? "This reply has no answer text" : COPY_LABEL[state]}
        onClick={() => answer !== null && copy(answer)}
      >
        <CopyFace state={state} />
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

/**
 * A transcript entry other than a user message. `thinkingOpen`: a reply's thinking shows open (it
 * is the newest); otherwise folded, until opened by hand. `onHold`: what holding a reply's text or
 * thinking on a touch screen does (opens its turn's sheet); tool rows keep the browser's own.
 */
function EntryView({
  entry,
  results,
  called,
  thinkingOpen,
  running,
  approval,
  rerun,
  onHold,
}: {
  entry: Exclude<ChatEntry, UserEntry>;
  results: Map<string, ToolResult>;
  called: Set<string>;
  thinkingOpen: boolean;
  running: boolean;
  approval: Approval | null;
  rerun: Rerun;
  onHold: (() => void) | null;
}) {
  const hold = useHold(onHold);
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
        <ToolRow
          name={entry.tool_name}
          args={null}
          result={entry}
          running={false}
          approval={null}
          rerun={null}
          callId={null}
        />
      );
    case "assistant":
      return (
        <div className="msg assistant">
          {entry.thinking !== null && (
            <details className="thinking" open={thinkingOpen}>
              <summary className="muted">
                <span className="glow">Thinking</span>
              </summary>
              <div className="muted" {...hold}>
                {entry.thinking}
              </div>
            </details>
          )}
          {entry.text !== null && (
            <div className="text" {...hold}>
              {entry.text}
            </div>
          )}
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
              rerun={rerun}
            />
          ))}
        </div>
      );
    case "system":
      return (
        <ContextRow title="System prompt" detail={snapshotDetail(entry.snapshot)} text={entry.text}>
          {entry.snapshot.problems.map((problem) => (
            <div key={problem} className="problem">
              {problem}
            </div>
          ))}
        </ContextRow>
      );
    case "context":
      return <ContextRow title="Context changed" detail={null} text={entry.text} />;
    case "compaction":
      return (
        <ContextRow
          title="Earlier messages summarized"
          detail={`from ~${compactTokens(entry.tokens_before)} tokens`}
          text={entry.summary}
        />
      );
    default: {
      // Every kind is handled above: a new one fails to compile here.
      const unhandled: never = entry;
      return unhandled;
    }
  }
}

/** What the model was told besides the conversation: folded to one line until opened. */
function ContextRow({
  title,
  detail,
  text,
  children,
}: {
  title: string;
  detail: string | null;
  text: string;
  children?: ReactNode;
}) {
  return (
    <details className="context-entry">
      <summary className="muted">
        {title}
        {detail !== null && <span className="small"> · {detail}</span>}
      </summary>
      {children}
      <div className="context-text">{text}</div>
    </details>
  );
}

/** A system prompt's context in a few words: where, how many folders, files, skills and notes. */
function snapshotDetail(snapshot: ContextSnapshot): string {
  const count = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
  const parts = [snapshot.computer];
  if (snapshot.folders.length > 0) parts.push(count(snapshot.folders.length, "folder"));
  if (snapshot.instructions.length > 0) {
    parts.push(snapshot.instructions.map((file) => file.path.split(/[\\/]/).pop()).join(", "));
  }
  if (snapshot.skills.length > 0) parts.push(count(snapshot.skills.length, "skill"));
  if (snapshot.notes.length > 0) parts.push(count(snapshot.notes.length, "note"));
  return parts.join(" · ");
}

function ToolRow({
  callId,
  name,
  args,
  result,
  running,
  approval,
  rerun,
}: {
  callId: string | null;
  name: string;
  args: string | null;
  result: ToolResult | null;
  running: boolean;
  approval: Approval | null;
  /** Null for a result whose call isn't in the page. */
  rerun: Rerun | null;
}) {
  const asking = result === null && approval !== null && approval.callId === callId;
  const review = result?.review ?? (asking ? approval.review : null);
  const [open, setOpen] = useState(false);
  const [clipped, setClipped] = useState(false);
  const argsLine = useRef<HTMLSpanElement>(null);
  const resultLine = useRef<HTMLDivElement>(null);
  // A call waiting for approval shows its arguments whole: the user sees what they allow.
  const whole = open || asking;
  const pairs = args === null ? null : argPairs(args);
  const output = result?.output ?? null;
  const ranFor = result?.duration_ms ?? null;
  // One line drops line breaks, so text that has them can always be opened.
  const multiline =
    (output?.includes("\n") ?? false) ||
    (pairs === null
      ? (args?.includes("\n") ?? false)
      : pairs.some(([, value]) => typeof value === "string" && value.includes("\n")));

  // Whether either line is cut short, measured while they are one line each (open, they wrap).
  useLayoutEffect(() => {
    if (whole) return;
    const lines = [argsLine.current, resultLine.current].filter((line) => line !== null);
    const measure = () => setClipped(lines.some((line) => line.scrollWidth > line.clientWidth));
    measure();
    const observer = new ResizeObserver(measure);
    for (const line of lines) observer.observe(line);
    return () => observer.disconnect();
  }, [whole, args, output]);

  let status: string;
  if (result !== null) status = result.is_error ? "error" : "ok";
  else if (asking) status = "needs your approval";
  // A later call of the same reply waits for the one being asked about.
  else if (approval !== null) status = "waiting";
  else status = running ? "running…" : "no result";
  const tone = result === null ? "" : result.is_error ? " error" : " ok";
  // Finished calls are green or red, as a block or a border (the toolStyle preference).
  const outcome = result === null ? (asking ? " asking" : "") : result.is_error ? " failed" : " ok";
  return (
    <div className={`call${outcome}${whole ? " whole" : ""}`}>
      <div className="call-line">
        <Icon name="tool" />
        <code className="call-name">{name}</code>
        <span ref={argsLine} className="call-args">
          {pairs === null
            ? args
            : pairs.map(([key, value], index) => (
                <span key={key} className="arg">
                  {!whole && index > 0 && ", "}
                  {/* One argument needs no name: "history_search plum". */}
                  {pairs.length > 1 && <span className="muted">{key}: </span>}
                  {valueText(value, whole)}
                </span>
              ))}
        </span>
        <span className={`call-status${tone}`}>{status}</span>
        {(clipped || multiline) && !asking && (
          <button
            type="button"
            className="icon-button call-toggle"
            aria-expanded={open}
            aria-label={open ? "Show less" : "Show all"}
            title={open ? "Show less" : "Show all"}
            onClick={() => setOpen(!open)}
          >
            <Icon name="chevron" />
          </button>
        )}
      </div>
      {output !== null && (
        <div className="call-line call-reply">
          <Icon name="result" />
          <div ref={resultLine} className="call-result">
            {whole ? prettyJson(output) : output}
          </div>
          {/* Calls from before the tools were renamed keep the old name. */}
          {(name === "agents_delegate" || name === "delegate") && <AgentLink output={output} />}
          {/* Outside the part cut to fit, so it always shows. None when the tool didn't run. */}
          {ranFor !== null && (
            <span className="call-time" title="How long the tool ran">
              {formatDuration(ranFor)}
            </span>
          )}
        </div>
      )}
      {review !== null && (
        <ReviewLine
          review={review}
          asking={asking}
          rerun={rerun !== null && callId !== null ? { blocked: rerun.blocked, run: () => rerun.run(callId) } : null}
        />
      )}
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
    </div>
  );
}

/**
 * A link to the agent a `delegate` call hired or briefed, which its result names first ("Hired
 * worker #12 (…)…", "Briefed manager #3 (…)…"); nothing for a refusal.
 */
function AgentLink({ output }: { output: string }) {
  const id = /^(?:Hired|Briefed) \w+ #(\d+) /.exec(output)?.[1];
  if (id === undefined) return null;
  return (
    <Link to={`/chat/${id}`} className="call-link">
      Open
    </Link>
  );
}

/**
 * A brief or a report: a message another agent wrote (`from`). Its first line names the sender,
 * and links to its chat; the rest is what it says. No Edit or Retry: it isn't the user's. A wake
 * (`timers`) is the chat's own message, `from` null: its heading links nowhere.
 */
function AgentMessage({ entry, from }: { entry: UserEntry; from: number | null }) {
  // "Brief from director #1 (…):\n\n…", "Report from worker #12 (…):\n\n…",
  // "Worker #12 (…) stopped without a final answer: …" (`agents::report`), or
  // "Timer set at 13:55 UTC:\n\n…" (`timers::fire_due`).
  const parts =
    /^([^\n]*?):\n\n([\s\S]*)$/.exec(entry.text) ?? /^(.* stopped without a final answer): ([\s\S]*)$/.exec(entry.text);
  const [heading, body] = parts === null ? [entry.text, ""] : [parts[1] ?? "", parts[2] ?? ""];
  return (
    <div className="user-message">
      <div className="msg agent">
        {from === null ? (
          <span className="agent-from">{heading}</span>
        ) : (
          <Link to={`/chat/${from}`} className="agent-from">
            {heading}
          </Link>
        )}
        {body !== "" && <div className="agent-body">{body}</div>}
      </div>
      <div className="msg-actions">
        <CopyButton text={entry.text} />
      </div>
    </div>
  );
}

const VERDICT_WORDS: Record<Verdict, string> = { allow: "allowed", deny: "denied", ask_user: "left to you" };

/** A review in a few words: "Reviewed · allowed · low risk · 180 ms". */
export function reviewLabel(review: ToolReview): string {
  switch (review.stage) {
    case "rule":
      return "Denied by the sentinel's rules";
    case "allowance":
      return "Run anyway: allowed by you";
    case "unreviewed":
      return "Not reviewed: left to you";
    case "screen":
    case "review": {
      const parts = [review.stage === "review" ? "Reviewed" : "Screened", VERDICT_WORDS[review.verdict]];
      if (review.risk !== null) parts.push(`${review.risk} risk`);
      parts.push(formatDuration(review.ms));
      return parts.join(" · ");
    }
  }
}

/**
 * The sentinel's review on a tool row: its verdict in a few words and, while the call is `asking`
 * the user or unless it allowed the call or a rule decided (the result says why), what the call
 * would do and why. A call that is asking after a review allowed it has a protected path. A
 * reviewer's denial offers Run anyway, once; `rerun` is null where it can't be offered.
 */
function ReviewLine({
  review,
  asking,
  rerun,
}: {
  review: ToolReview;
  asking: boolean;
  rerun: { blocked: string | null; run: () => void } | null;
}) {
  const why = asking || (review.verdict !== "allow" && review.stage !== "rule");
  const offer = review.stage === "review" && review.verdict === "deny";
  return (
    <div className="call-review">
      <div className="call-line">
        <Icon name="shield" />
        <span className="call-review-label" title={why ? undefined : review.reason}>
          {reviewLabel(review)}
        </span>
      </div>
      {why && (
        <div className="call-review-why">
          {review.summary !== null && <p>{review.summary}</p>}
          <p className="muted">{review.reason}</p>
          {asking && review.verdict === "allow" && (
            <p className="muted">You're asked anyway: its path usually holds secrets or runs code.</p>
          )}
        </div>
      )}
      {offer &&
        rerun !== null &&
        (review.run_anyway ? (
          <p className="call-review-why muted">You chose Run anyway.</p>
        ) : (
          <div className="approve">
            <button
              type="button"
              disabled={rerun.blocked !== null}
              title={rerun.blocked ?? "The model makes this call again, and it runs once"}
              onClick={rerun.run}
            >
              Run anyway
            </button>
          </div>
        ))}
    </div>
  );
}

/** A tool call's arguments as name-value pairs; null when they aren't a JSON object. */
function argPairs(args: string): [string, unknown][] | null {
  try {
    const value: unknown = JSON.parse(args);
    return typeof value === "object" && value !== null && !Array.isArray(value) ? Object.entries(value) : null;
  } catch {
    // The model's arguments may not be JSON: they show as written.
    return null;
  }
}

/** An argument's value: a string as is, anything else as JSON, indented when shown `whole`. */
function valueText(value: unknown, whole: boolean): string {
  return typeof value === "string" ? value : JSON.stringify(value, null, whole ? 2 : undefined);
}

/** Indents `text` if it is JSON; a tool's output may not be (an error, or cut short), so otherwise as is. */
function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}
