import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useLocation, useNavigate } from "react-router";
import { api, ApiError, json } from "./api";
import type { AgentsPage } from "./bindings/AgentsPage";
import { AskCard } from "./ask-card";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { CompactRequest } from "./bindings/CompactRequest";
import type { Decision } from "./bindings/Decision";
import type { DirectorUpdate } from "./bindings/DirectorUpdate";
import type { NewChatMessage } from "./bindings/NewChatMessage";
import type { NewSession } from "./bindings/NewSession";
import type { NewSessionReply } from "./bindings/NewSessionReply";
import type { QueuedMessage } from "./bindings/QueuedMessage";
import type { RunAnyway } from "./bindings/RunAnyway";
import type { SendReply } from "./bindings/SendReply";
import type { Session } from "./bindings/Session";
import type { SessionState } from "./bindings/SessionState";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import type { ShowBranch } from "./bindings/ShowBranch";
import { Composer, useDraftFiles } from "./composer";
import { chatFile } from "./continue-chat";
import { errorText, useLoad } from "./load";
import { MessageRail } from "./message-rail";
import { archivedIn } from "./needs-you";
import { useSessionEvents } from "./session-events";
import { pausedNote } from "./status";
import { lastChatModel } from "./model-picker";
import {
  providerRuns,
  useOpenChat,
  useChatList,
  useCatalogs,
  type ChatView,
  type ConfigPatch,
  type ToolPolicies,
} from "./shell-state";
import { OnboardingBanner } from "./onboarding-banner";
import { PasskeyNotes } from "./passkey-notes";
import { PhoneNudge } from "./phone-nudge";
import { HARNESS_LABELS, harnessOf } from "./harnesses";
import type { Approval, Rerun } from "./entry-view";
import type { MessageActions, UserEntry } from "./message-actions";
import { Transcript } from "./transcript";

/** A draft's defaults, kept stable so the published view only changes when something does. */
const NONE: string[] = [];
const NO_POLICIES: ToolPolicies = {};

/** `entries` plus the `incoming` ones that are newer than its last. Ids only ever grow. */
function append(entries: ChatEntry[], incoming: ChatEntry[]): ChatEntry[] {
  const last = entries.at(-1)?.id ?? 0;
  const fresh = incoming.filter((entry) => entry.id > last);
  return fresh.length === 0 ? entries : [...entries, ...fresh];
}

/**
 * How far above the end of the transcript still counts as being at the end, in pixels. A reply
 * that grows keeps the end in view only from there: scrolled further up, the reader is reading.
 */
const END_SLACK = 32;

/** Every agent below session `id`: those it hired, and theirs. */
function below(sessions: Session[], id: number): Session[] {
  return sessions.filter((s) => s.parent_id === id).flatMap((child) => [child, ...below(sessions, child.id)]);
}

/**
 * The toolsets that reach past the chat, which a No memory chat never has: other chats, the
 * team's wiki and the Director's notes (tools.rs `MEMORY_TOOLSETS`).
 */
const MEMORY = ["history", "notes", "wiki"];

/**
 * One chat: a session's transcript, or (`initial` null) a draft whose config lives here until
 * the first message creates the session. Publishes its config to the shell for the right
 * sidebar. Mount it with `key` set to the session id, so each session starts clean. `inTeam`: it
 * sits in the team view's panel, so its composer keeps its config line under the box instead of
 * handing it to the page's bottom bar. A chat someone shared with you is read only: who shared it
 * in place of the composer, and no message actions, approvals or Run anyway
 * (`plans/chat-sharing.md`).
 */
export function Conversation({ initial, inTeam }: { initial: SessionState | null; inTeam: boolean }) {
  const navigate = useNavigate();
  const { setView } = useOpenChat();
  const { refreshSessions, sessions } = useChatList();
  const { defaults, models, providers, teams, director } = useCatalogs();
  const [session, setSession] = useState<Session | null>(initial?.session ?? null);
  const [entries, setEntries] = useState(initial?.entries ?? []);
  /** Whether the branch has entries older than the first on screen (`SessionState.has_older`). */
  const [hasOlder, setHasOlder] = useState(initial?.has_older ?? false);
  const [running, setRunning] = useState(initial?.session.running ?? false);
  /** The sentinel's review of the call waiting for approval, when its review left it to the user. */
  const [awaitingReview, setAwaitingReview] = useState(initial?.awaiting_review ?? null);
  /** Messages sent while the turn ran, waiting for its next step (or for the next message). */
  const [queued, setQueued] = useState<QueuedMessage[]>(initial?.queued ?? []);
  /** Labels of long user messages, by entry id; a message without one shows its first words. */
  const [labels, setLabelsTo] = useState<Labels>(initial?.summaries ?? {});
  /** Keeps `labels` the same object while they don't change, so the rail doesn't re-measure. */
  const setLabels = useCallback(
    (next: Labels) => setLabelsTo((current) => (sameLabels(current, next) ? current : next)),
    [],
  );
  const [draft, setDraft] = useState<ConfigPatch>({});
  const [deciding, setDeciding] = useState(false);
  /** An edit, retry or version switch is on its way to the daemon. */
  const [acting, setActing] = useState(false);
  const [text, setText] = useState("");
  const draftFiles = useDraftFiles();
  const location = useLocation();
  /** A draft's files from Continue in my chat (`handOff`) were attached. */
  const handedOff = useRef(false);
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const lastId = useRef(0);
  /** The id of the oldest entry on screen, which a read of older ones is above. */
  const firstId = useRef(0);
  /** Whether the end of the transcript is in view, so new text should keep it there. */
  const atEnd = useRef(true);
  /** The scroll position from the bottom to keep while older entries go in above. */
  const keepFromBottom = useRef<number | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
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
  /** The account's limit on turns on their own, for the pause note; the usual one until it has loaded. */
  const unattendedTurns = director.settings.status === "ready" ? director.settings.data.unattended_turns : null;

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
  // The asks you hold from agents below a chat nobody hired show in it, as on the Agents page
  // (`plans/shared-pages.md`). Its page is read only while one waits, and again as they change.
  const archived = sessions.status === "ready" ? archivedIn(sessions.data) : null;
  const heldBelow =
    session?.parent_id === null && session.shared_by === null
      ? agents.filter(
          (agent) => agent.awaiting_approval !== null && agent.awaiting_with === null && !archived?.has(agent.id),
        )
      : [];
  const heldKey = heldBelow.map((agent) => `${agent.id}:${agent.awaiting_approval}`).join(",");
  const [heldPage] = useLoad<AgentsPage>(heldKey === "" ? null : "/agents", heldKey);
  const heldAsks =
    heldPage.status === "ready"
      ? heldPage.data.asks.filter((ask) => heldBelow.some((agent) => agent.id === ask.session))
      : [];
  const paused = listedSession?.paused ?? session?.paused ?? null;
  const timer = listedSession !== undefined ? listedSession.timer : (session?.timer ?? null);
  const jobs = listedSession !== undefined ? listedSession.jobs : (session?.jobs ?? []);
  // A hire's is its chat's, which the list has fresh when it changes there.
  const autopilot = listedSession?.autopilot ?? session?.autopilot ?? draftAutopilot;

  // Older entries going in above leave what's on screen where it was; anything else new keeps the
  // end in view if it was.
  useLayoutEffect(() => {
    const area = scroller.current;
    if (keepFromBottom.current === null || area === null) return;
    area.scrollTop = area.scrollHeight - keepFromBottom.current;
    keepFromBottom.current = null;
  }, [entries]);
  useEffect(() => {
    lastId.current = entries.at(-1)?.id ?? 0;
    firstId.current = entries[0]?.id ?? 0;
    if (atEnd.current) end.current?.scrollIntoView({ block: "end" });
  }, [entries]);
  // When the scroll area changes height (the message box growing as you type, the window
  // resizing), the end of the transcript stays in view if it was. What happens inside the
  // transcript doesn't resize the area, so opening a tool call or thinking never scrolls.
  const hasTranscript = session !== null;
  useEffect(() => {
    const area = scroller.current;
    if (area === null) return;
    const onScroll = () => {
      atEnd.current = area.scrollHeight - area.scrollTop - area.clientHeight <= END_SLACK;
    };
    area.addEventListener("scroll", onScroll, { passive: true });
    return () => area.removeEventListener("scroll", onScroll);
  }, [hasTranscript]);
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

  // While a turn runs, follow the session's events.
  const lastEntryId = entries.at(-1)?.id ?? 0;
  const { live, streamError } = useSessionEvents({
    sessionId,
    running,
    after: lastEntryId,
    onState: (state) => {
      setEntries((entries) => append(entries, state.entries));
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setLabels(state.summaries);
      if (!state.session.running) setRunning(false);
    },
  });
  useEffect(() => {
    if (live !== null && atEnd.current) end.current?.scrollIntoView({ block: "end" });
  }, [live]);
  useEffect(() => {
    if (!running || sessionId === null) setStopping(false);
  }, [running, sessionId]);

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
      const update: SessionUpdate = {
        model: null,
        hidden_toolsets: null,
        tool_policies: null,
        provider: null,
        autopilot: on,
      };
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
  // A draft starts on the model of the chat used last, else the daemon's default; what it picks,
  // even a level alone, goes over that.
  const lastModel = useMemo(
    () =>
      session === null && sessions.status === "ready"
        ? lastChatModel(sessions.data, (id) => providerRuns(providers, id))
        : null,
    [session, sessions, providers],
  );
  const picked: ConfigPatch = lastModel === null ? draft : { ...lastModel, ...draft };
  const provider = session?.provider ?? picked.provider ?? shown?.provider ?? null;
  const model = session?.model ?? picked.model ?? shown?.model ?? null;
  const modelMachineId = session !== null ? session.model_machine_id : (picked.modelMachineId ?? null);
  // A session's null is a choice (the model's default), not a gap to fill from the draft.
  const effort = session !== null ? session.effort : (picked.effort ?? null);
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
  const fallback =
    usable === null ? null : ((usable.find((team) => team.id === newest) ?? usable[0] ?? null)?.id ?? null);
  const teamId = session !== null ? session.team_id : (draft.teamId ?? fallback);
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
  // Kept stable while the entries and labels don't change, so the rail doesn't re-measure for no
  // reason.
  const railMessages = useMemo(
    () =>
      entries
        .filter((entry): entry is UserEntry => entry.kind === "user")
        .map((entry) => ({ id: entry.id, text: entry.text, summary: labels[entry.id] ?? null })),
    [entries, labels],
  );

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
        setLabels(state.summaries);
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
        // A model picked on the draft, or the last chat's, brought its limit; the default model's
        // comes from its provider's list (the open chat's, so loaded by now unless it failed).
        const listed = models.status === "ready" ? models.data.models.find((m) => m.id === model) : undefined;
        const input: NewSession = {
          text,
          files,
          provider: picked.provider ?? null,
          model: picked.model ?? null,
          model_machine_id: picked.modelMachineId ?? null,
          effort: picked.effort ?? null,
          max_output_tokens: picked.maxOutputTokens ?? listed?.max_output_tokens ?? null,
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
        // Your own message brings the end into view, wherever you were.
        atEnd.current = true;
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
      atEnd.current = true;
      setEntries(state.entries);
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setLabels(state.summaries);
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
      atEnd.current = true;
      setEntries(state.entries);
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setLabels(state.summaries);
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
      atEnd.current = true;
      setEntries(state.entries);
      setHasOlder(state.has_older);
      setSession(state.session);
      setAwaitingReview(state.awaiting_review);
      setQueued(state.queued);
      setLabels(state.summaries);
      setRunning(state.session.running);
      refreshSessions();
    } catch (cause) {
      setError(errorText(cause));
      if (cause instanceof ApiError && cause.status === 409) setRunning(true);
    } finally {
      setActing(false);
    }
  }

  /** Puts the page of entries above the oldest on screen in front of it. */
  async function showOlder() {
    const first = firstId.current;
    if (session === null || loadingOlder || first === 0) return;
    setLoadingOlder(true);
    setError(null);
    try {
      const state = await api<SessionState>(`/sessions/${session.id}?before=${first}`);
      // Another branch went on screen meanwhile: these are above something no longer shown.
      if (firstId.current !== first) return;
      const area = scroller.current;
      keepFromBottom.current = area === null ? null : area.scrollHeight - area.scrollTop;
      setEntries((current) => [...state.entries.filter((entry) => entry.id < first), ...current]);
      setHasOlder(state.has_older);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setLoadingOlder(false);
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

  // A draft opened by Continue in my chat starts with the shared chat's file, once: the state is
  // cleared, so a reload doesn't attach it again.
  const handed = (location.state as { attach?: unknown } | null)?.attach;
  const attachDraft = draftFiles.attach;
  useEffect(() => {
    if (initial !== null || handedOff.current || !Array.isArray(handed)) return;
    handedOff.current = true;
    attachDraft(handed.filter((file): file is File => file instanceof File));
    void navigate(location.pathname, { replace: true, state: null });
  }, [initial, handed, attachDraft, navigate, location.pathname]);

  /** Opens a new chat of your own with this shared one's messages attached as a Markdown file. */
  async function handOff() {
    if (session === null) return;
    setError(null);
    try {
      const file = await chatFile(session, entries, hasOlder);
      void navigate("/chat", { state: { attach: [file] } });
    } catch (cause) {
      setError(errorText(cause));
    }
  }

  const sharedBy = session?.shared_by ?? null;
  const awaiting = running || sharedBy !== null ? null : (session?.awaiting_approval ?? null);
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

  const composer =
    sharedBy !== null ? (
      <div className="composer docked">
        <div className="notice shared-note">
          <span role="note">Shared by {sharedBy}</span>
          <button type="button" className="link" onClick={() => void handOff()}>
            Continue in my chat
          </button>
        </div>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </div>
    ) : (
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
        note={paused === null ? null : pausedNote(paused, listedSession ?? session, unattendedTurns)}
        timer={timer}
        onCancelTimer={() => void cancelTimer()}
        jobs={jobs}
        onStopJob={(job) => void stopJob(job)}
      />
    );

  // A draft has no transcript yet: the composer floats in the middle of the page, with what's left
  // to set up over it. Its Memory switch is in the bottom-right corner (RightBottomCorner).
  if (session === null) {
    return (
      <div className="chat chat-draft">
        <OnboardingBanner view={view} />
        {composer}
        <PasskeyNotes />
        <PhoneNudge />
      </div>
    );
  }

  return (
    <div className="chat">
      <div className="chat-main">
        {/* One line has nowhere to jump to, and reads as a stray mark. */}
        {railMessages.length > 1 && <MessageRail messages={railMessages} scroller={scroller} />}
        <div ref={scroller} className="chat-scroll">
          <div className="chat-column transcript" role="log" aria-live="polite" aria-label="Conversation">
            {hasOlder && (
              <p className="small">
                <button type="button" className="link" disabled={loadingOlder} onClick={() => void showOlder()}>
                  {loadingOlder ? "Loading…" : "Show older"}
                </button>
              </p>
            )}
            <Transcript
              sessionId={session.id}
              entries={entries}
              running={running}
              live={live}
              approval={approval}
              rerun={sharedBy === null ? rerun : null}
              actions={sharedBy === null ? actions : null}
              fold={session.parent_id === null ? { working: agents.filter((agent) => agent.running).length } : null}
            />
            {heldAsks.map((ask) => (
              <AskCard key={`${ask.session}:${ask.call_id}`} ask={ask} decided={refreshSessions} />
            ))}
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

type Labels = SessionState["summaries"];

/** Whether `a` and `b` hold the same labels for the same messages. */
function sameLabels(a: Labels, b: Labels): boolean {
  const ours = Object.entries(a);
  const theirs = b as Record<string, string>;
  return ours.length === Object.keys(theirs).length && ours.every(([id, label]) => theirs[id] === label);
}
