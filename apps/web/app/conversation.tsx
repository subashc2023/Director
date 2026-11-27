import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router";
import { api, ApiError, json } from "./api";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { CompactRequest } from "./bindings/CompactRequest";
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
import { Composer, useDraftFiles } from "./composer";
import { errorText } from "./load";
import { MessageRail } from "./message-rail";
import { formatUsd } from "./money";
import { providerReady, useShell, type ChatView, type ConfigPatch, type ToolPolicies } from "./shell-state";
import { firstRunSteps, type FirstRunStep } from "./first-run";
import { PasskeyNotes } from "./passkey-notes";
import { PhoneNudge } from "./phone-nudge";
import type { SettingsTab } from "./settings-dialog";
import { HARNESS_LABELS, harnessOf } from "./harnesses";
import {
  AgentMessage,
  EntryView,
  LiveReply,
  type Approval,
  type LiveCall,
  type Rerun,
  type ToolResult,
} from "./entry-view";
import { ReplyActions, UserMessage, type MessageActions, type Turn, type UserEntry } from "./message-actions";

/** How long after a refused events stream a new one opens, while the turn runs. */
const RECONNECT_MS = 1000;
/** A draft's defaults, kept stable so the published view only changes when something does. */
const NONE: string[] = [];
const NO_POLICIES: ToolPolicies = {};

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
 * sidebar. Mount it with `key` set to the session id, so each session starts clean. `inTeam`: it
 * sits in the team view's panel, so its composer keeps its config line under the box instead of
 * handing it to the page's bottom bar.
 */
export function Conversation({ initial, inTeam }: { initial: SessionState | null; inTeam: boolean }) {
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
  const draftFiles = useDraftFiles();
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
  /** A draft's Memory switch (in the bottom-right corner); off, its chat starts without past chats or the wiki. */
  const [draftMemory, setDraftMemory] = useState(true);
  /** A draft's Autopilot switch; a new chat starts with it off. */
  const [draftAutopilot, setDraftAutopilot] = useState(false);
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
  // A hire's is its chat's, which the list has fresh when it changes there.
  const autopilot = listedSession?.autopilot ?? session?.autopilot ?? draftAutopilot;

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
  const hired = session?.parent_id != null;
  const setAutopilot = useCallback(
    async (on: boolean) => {
      if (sessionId === null) {
        setDraftAutopilot(on);
        return;
      }
      setConfigError(null);
      const update: SessionUpdate = { model: null, hidden_toolsets: null, tool_policies: null, provider: null, autopilot: on };
      try {
        setSession(await api<Session>(`/sessions/${sessionId}`, json("PATCH", update)));
        refreshSessions();
      } catch (cause) {
        setConfigError(errorText(cause));
      }
    },
    [sessionId, refreshSessions],
  );
  const setAutopilotQuietly = useCallback((on: boolean) => void setAutopilot(on), [setAutopilot]);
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
      memory,
      setMemory: session === null ? setDraftMemory : null,
      autopilot,
      setAutopilot: hired ? null : setAutopilotQuietly,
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
      memory,
      autopilot,
      hired,
      setAutopilotQuietly,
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

  /**
   * Sends the message box's text and files (the composer sends only once they're read and none is
   * refused); while a turn runs, the daemon queues it for the turn.
   */
  async function send() {
    if ((text.trim() === "" && draftFiles.files.length === 0) || sending) return;
    const sent = draftFiles.files;
    const files = sent.map((file) => ({ name: file.name, data: file.data }));
    setSending(true);
    setError(null);
    try {
      if (session === null) {
        // A model picked on the draft brought its limit; the default model's comes from its
        // provider's list (the open chat's, so loaded by now unless it failed).
        const listed = models.status === "ready" ? models.data.models.find((m) => m.id === model) : undefined;
        const input: NewSession = {
          text,
          files,
          provider: draft.provider ?? null,
          model: draft.model ?? null,
          model_machine_id: draft.modelMachineId ?? null,
          effort: draft.effort ?? null,
          max_output_tokens: draft.maxOutputTokens ?? listed?.max_output_tokens ?? null,
          memory: draftMemory,
          autopilot: draftAutopilot,
          folders: draft.folders ?? [],
          machine_id: draft.machineId ?? null,
          team_id: teamId,
        };
        const reply = await api<NewSessionReply>("/sessions", json("POST", input));
        refreshSessions();
        void navigate(`/chat/${reply.session.id}`);
        return;
      }
      const input: NewChatMessage = { text, version_of: null, files };
      const reply = await api<SendReply>(`/sessions/${session.id}/messages`, json("POST", input));
      setText("");
      draftFiles.drop(sent.map((file) => file.key));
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
   * text), with the message's files `keep`, and follows the branch it starts. Whether it was
   * accepted.
   */
  async function sendVersion(versionOf: number, text: string, keep: number[]): Promise<boolean> {
    if (session === null || running || acting) return false;
    setActing(true);
    setError(null);
    try {
      const input: NewChatMessage = { text, version_of: versionOf, keep };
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
      inTeam={inTeam}
      view={view}
      text={text}
      onText={setText}
      files={draftFiles.files}
      onAttach={draftFiles.attach}
      onRemoveFile={draftFiles.remove}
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

  // A draft has no transcript yet: the composer floats in the middle of the page, with the first
  // run's checklist under it. Its Memory switch is in the bottom-right corner (RightBottomCorner).
  if (session === null) {
    return (
      <div className="chat chat-draft">
        {composer}
        <FirstRun />
        <PasskeyNotes />
        <PhoneNudge />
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
                      <UserMessage sessionId={session.id} entry={first} actions={actions} />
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

const FIRST_RUN: Record<FirstRunStep, { label: string; tab: SettingsTab }> = {
  key: { label: "Add a key", tab: "providers" },
  machine: { label: "Add a machine (optional)", tab: "machines" },
};

/** Under an empty draft, while the account has no chats: what's left to set up, each opening its Settings tab. */
function FirstRun() {
  const { sessions, providers, machines, setSettings } = useShell();
  if (sessions.status !== "ready" || providers.status !== "ready" || machines.status !== "ready") return null;
  const steps = firstRunSteps({
    chats: sessions.data.length,
    providerReady: providers.data.some(providerReady),
    machines: machines.data.machines.length,
  });
  if (steps.length === 0) return null;
  return (
    <ul className="first-run" aria-label="Set up">
      {steps.map((step) => (
        <li key={step}>
          <button type="button" className="link" onClick={() => setSettings(FIRST_RUN[step].tab)}>
            {FIRST_RUN[step].label}
          </button>
        </li>
      ))}
    </ul>
  );
}
