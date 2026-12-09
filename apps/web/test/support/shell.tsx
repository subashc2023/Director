import type { ReactNode } from "react";
import { MemoryRouter } from "react-router";
import type { ChatEntry } from "../../app/bindings/ChatEntry";
import type { Session } from "../../app/bindings/Session";
import type { SessionState } from "../../app/bindings/SessionState";
import { LOADING } from "../../app/load";
import { CatalogsContext, ChatListContext, OpenChatContext, PageContext, type ShellState } from "../../app/shell-state";

const noop = () => {};

/** A signed-in shell with nothing loaded yet and every action a no-op; `overrides` replaces fields. */
export function shellState(overrides: Partial<ShellState> = {}): ShellState {
  return {
    view: null,
    setView: noop,
    sessions: LOADING,
    refreshSessions: noop,
    shared: LOADING,
    waiting: 0,
    defaults: LOADING,
    models: LOADING,
    reloadModels: noop,
    modelLists: { get: () => LOADING, reload: noop, wantAll: noop },
    pins: { pins: LOADING, save: noop, error: null },
    tools: LOADING,
    reloadTools: noop,
    providers: LOADING,
    reloadProviders: noop,
    machines: LOADING,
    reloadMachines: noop,
    modelMachines: LOADING,
    reloadModelMachines: noop,
    orgs: LOADING,
    reloadOrgs: noop,
    teams: LOADING,
    visibility: { rules: LOADING, save: noop, error: null, reload: noop },
    director: { settings: LOADING, save: noop, error: null, reload: noop },
    context: LOADING,
    reloadContext: noop,
    settings: null,
    setSettings: noop,
    bottomSlot: null,
    setBottomSlot: noop,
    wikiChanged: 0,
    wikiSaved: noop,
    limited: false,
    ...overrides,
  };
}

/**
 * `children` inside a memory router, at `at` (default `/`), and the shell `value`; render it again
 * with another value to change it.
 */
export function InShell({ value, at, children }: { value: ShellState; at?: string; children: ReactNode }) {
  const { view, setView, context, reloadContext, bottomSlot, setBottomSlot, ...rest } = value;
  const {
    sessions,
    refreshSessions,
    shared,
    waiting,
    settings,
    setSettings,
    wikiChanged,
    wikiSaved,
    limited,
    ...catalogs
  } = rest;
  return (
    <MemoryRouter initialEntries={at === undefined ? undefined : [at]}>
      <PageContext value={{ settings, setSettings, wikiChanged, wikiSaved, limited }}>
        <ChatListContext value={{ sessions, refreshSessions, shared, waiting }}>
          <CatalogsContext value={catalogs}>
            <OpenChatContext value={{ view, setView, context, reloadContext, bottomSlot, setBottomSlot }}>
              {children}
            </OpenChatContext>
          </CatalogsContext>
        </ChatListContext>
      </PageContext>
    </MemoryRouter>
  );
}

/** What happy-dom leaves out and the chat calls. */
export function stubLayout() {
  Element.prototype.scrollIntoView = noop;
}

const AT = "2026-11-28T10:00:00Z";

/** A chat with the Director, idle, with every field set. */
export function session(overrides: Partial<Session> = {}): Session {
  return {
    id: 7,
    title: "A chat",
    role: "foreman",
    parent_id: null,
    agent_type: null,
    paused: null,
    model: "claude-opus-5-5",
    hidden_toolsets: [],
    tool_policies: {},
    memory: true,
    awaiting_approval: null,
    awaiting_with: null,
    provider: "anthropic",
    model_machine_id: null,
    effort: null,
    max_output_tokens: null,
    folders: [],
    machine_id: null,
    team_id: 1,
    starred: false,
    archived: false,
    autopilot: false,
    schedule_id: null,
    ticket_id: null,
    shared: false,
    shared_by: null,
    running: false,
    timer: null,
    jobs: [],
    created_at: AT,
    updated_at: AT,
    ...overrides,
  };
}

export function userEntry(id: number, text: string): ChatEntry {
  return { kind: "user", id, text, files: [], from: null, created_at: AT, versions: [id] };
}

export function reply(id: number, text: string): ChatEntry {
  return {
    kind: "assistant",
    id,
    text,
    thinking: null,
    tool_calls: [],
    model: "claude-opus-5-5",
    cost: null,
    prompt_tokens: null,
    completion_tokens: null,
    created_at: AT,
    to_user: false,
  };
}

export function sessionState(
  of: Session,
  entries: ChatEntry[],
  summaries: SessionState["summaries"] = {},
): SessionState {
  return { session: of, entries, has_older: false, awaiting_review: null, queued: [], summaries };
}
