import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, json } from "./api";
import type { DirectorSettings } from "./bindings/DirectorSettings";
import type { DirectorUpdate } from "./bindings/DirectorUpdate";
import type { Effort } from "./bindings/Effort";
import type { MachineList } from "./bindings/MachineList";
import type { ModelPin } from "./bindings/ModelPin";
import type { ModelPins } from "./bindings/ModelPins";
import type { ModelVisibility } from "./bindings/ModelVisibility";
import type { Org } from "./bindings/Org";
import type { Policy } from "./bindings/Policy";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { Session } from "./bindings/Session";
import type { SessionContext } from "./bindings/SessionContext";
import type { SessionDefaults } from "./bindings/SessionDefaults";
import type { TeamMachine } from "./bindings/TeamMachine";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import type { User } from "./bindings/User";
import type { VisibilityRule } from "./bindings/VisibilityRule";
import { harnessModels, harnessOf } from "./harnesses";
import { errorText, LOADING, useLoad, useSaved, type Loadable, type SavedSpec } from "./load";
import { MACHINE_PROVIDER, modelMachines, modelSource, sourceMachine, type ModelMachine } from "./model-picker";
import { needsYou } from "./needs-you";
import { usePrefs } from "./prefs";
import type { SettingsView } from "./settings-dialog";
import { usableTeams, type UsableTeam } from "./teams";
import { useSessions } from "./sessions-stream";

/** One empty list, so a hook that depends on the machines doesn't rerun for a new one each render. */
const NO_MACHINES: readonly ModelMachine[] = [];

/**
 * The open chat as the shell's right sidebar and the composer see it. The chat page
 * owns the state and publishes this; on a draft (`session` null) nothing exists on the daemon
 * yet and the config is what the first message will create the session with.
 */
export interface ChatView {
  session: Session | null;
  /**
   * The session's provider and model; on a draft, the ones picked so far, else the daemon's
   * defaults (null until those have loaded).
   */
  provider: string | null;
  model: string | null;
  /**
   * For provider "machine": the machine (`GET /api/machines`) its model runs on; null otherwise,
   * or once that machine was removed.
   */
  modelMachineId: number | null;
  /** The thinking level picked; null: the model's default. */
  effort: Effort | null;
  /** Toolsets the model isn't offered; with `sharedTools`, the Director's. */
  hiddenToolsets: string[];
  /** Each tool's policy; a tool that isn't in it is allowed, an MCP tool asks (`policyOf`). */
  toolPolicies: ToolPolicies;
  /**
   * The tool settings are the Director's (a chat with it, or a draft): changing them changes every
   * chat with the Director.
   */
  sharedTools: boolean;
  /** Whether the chat reaches past itself (other chats, the wiki, the notes). A draft's is its switch. */
  memory: boolean;
  /** Sets a draft's memory; null once the chat exists, which keeps the memory it started with. */
  setMemory: ((on: boolean) => void) | null;
  /** Whether the sentinel answers the asks of the chat's tree (`Session.autopilot`). A draft's is its switch. */
  autopilot: boolean;
  /** Sets a draft's or a chat's Autopilot; null for a hire, which has its chat's. */
  setAutopilot: ((on: boolean) => void) | null;
  /** Toolsets it never has, whatever the settings say: a No memory chat's (`MEMORY`). */
  lockedToolsets: string[];
  /** The folders its file tools work in; on a draft, the ones picked so far. */
  folders: string[];
  /** The machine (`GET /api/machines`) the folders are on; null: this computer. */
  machineId: number | null;
  /**
   * The team whose keys pay for its calls. On a draft, the one picked, else the newest chat's if
   * the account may still use it, else its personal team; null until the teams have loaded.
   */
  teamId: number | null;
  running: boolean;
  /** The newest transcript entry's id (0 for none): the context refetches when it changes. */
  lastEntryId: number;
  /** Why the last config change was refused, if it was. */
  configError: string | null;
  /** Changes the fields given; `toolPolicies` is merged into the current ones. */
  setConfig: (patch: ConfigPatch) => void;
  /** Compacts the conversation now: a turn that writes its summary. Nothing on a draft. */
  compact: () => void;
}

export type ToolPolicies = { [name in string]: Policy };

export interface ConfigPatch {
  provider?: string;
  model?: string;
  /** Set with the model: its machine for provider "machine", else null (`pickConfig`). */
  modelMachineId?: number | null;
  /** null: back to the model's default. */
  effort?: Effort | null;
  /**
   * Most tokens a reply may use; null: the daemon's default, from the model. Set with the model,
   * to the model's own limit (`pickConfig`).
   */
  maxOutputTokens?: number | null;
  hiddenToolsets?: string[];
  toolPolicies?: ToolPolicies;
  /** Replaces the list; [] for none. */
  folders?: string[];
  /**
   * Moves the folders to this machine; null: this computer. Without `folders` in the same patch,
   * the chat then has none, as the daemon does.
   */
  machineId?: number | null;
  /** Moves the chat to this team, whose keys pay from its next call. */
  teamId?: number;
  /** An agent's new budget, in nanodollars: more than 0. */
  budget?: number;
}

/** The account's model visibility rules (`model-visibility.ts` applies them). */
export interface Visibility {
  /** The rules in force; saved ones show at once, before the daemon has answered. */
  rules: Loadable<VisibilityRule[]>;
  /** Replaces the whole list. Saves go out in order. */
  save: (rules: VisibilityRule[]) => void;
  /** Why the last save was refused, if it was; the rules are then the daemon's. */
  error: string | null;
  /** Reads the rules again. */
  reload: () => void;
}

const VISIBILITY: SavedSpec<ModelVisibility, VisibilityRule[]> = {
  path: "/models/visibility",
  read: (body) => body.rules,
  write: (rules) => ({ rules }),
};

function useVisibility(): Visibility {
  const { value, save, error, reload } = useSaved(VISIBILITY);
  return useMemo(() => ({ rules: value, save, error, reload }), [value, save, error, reload]);
}

/** The models the account pinned to the top of the model dropdown. */
export interface Pins {
  /** The pins in force; saved ones show at once, before the daemon has answered. */
  pins: Loadable<ModelPin[]>;
  /** Replaces the whole list. Saves go out in order. */
  save: (pins: ModelPin[]) => void;
  /** Why the last save was refused, if it was; the pins are then the daemon's. */
  error: string | null;
}

const PINS: SavedSpec<ModelPins, ModelPin[]> = {
  path: "/models/pins",
  read: (body) => body.pins,
  write: (pins) => ({ pins }),
};

/** As `useVisibility`, for the pins. */
function usePins(): Pins {
  const { value, save, error } = useSaved(PINS);
  return useMemo(() => ({ pins: value, save, error }), [value, save, error]);
}

/** The account's Director: what every chat with it shares (`/api/director`). */
export interface Director {
  /** The settings in force; saved ones show at once, before the daemon has answered. */
  settings: Loadable<DirectorSettings>;
  /** Changes the fields given; policies merge into the current ones. Saves go out in order. */
  save: (update: DirectorUpdate) => void;
  /** Why the last save was refused, if it was; the settings are then the daemon's. */
  error: string | null;
  /** Reads the settings again. */
  reload: () => void;
}

/** As `useVisibility`, for the Director's settings, which a save changes in part. */
function useDirector(): Director {
  const [loaded, reload] = useLoad<DirectorSettings>("/director");
  const [saved, setSaved] = useState<DirectorSettings | null>(null);
  const [error, setError] = useState<string | null>(null);
  const queue = useRef(Promise.resolve());
  const current = saved ?? (loaded.status === "ready" ? loaded.data : null);
  const save = useCallback(
    (update: DirectorUpdate) => {
      if (current !== null) {
        setSaved({
          allowance: update.allowance ?? current.allowance,
          hidden_toolsets: update.hidden_toolsets ?? current.hidden_toolsets,
          tool_policies: { ...current.tool_policies, ...update.tool_policies },
          asks_go_to: update.asks_go_to ?? current.asks_go_to,
          unattended_turns: update.unattended_turns ?? current.unattended_turns,
          context_warn_tokens: update.context_warn_tokens ?? current.context_warn_tokens,
          context_warn_percent: update.context_warn_percent ?? current.context_warn_percent,
          context_warn_every_percent: update.context_warn_every_percent ?? current.context_warn_every_percent,
          context_compact_percent: update.context_compact_percent ?? current.context_compact_percent,
          context_compact_tokens: update.context_compact_tokens ?? current.context_compact_tokens,
          compaction: update.compaction ?? current.compaction,
          memory: update.memory ?? current.memory,
        });
      }
      setError(null);
      queue.current = queue.current.then(async () => {
        try {
          await api<DirectorSettings>("/director", json("PATCH", update));
          // Saved before the settings had loaded: nothing showed it.
          if (current === null) reload();
        } catch (cause) {
          setError(errorText(cause));
          setSaved(null);
          reload();
        }
      });
    },
    [current, reload],
  );
  return useMemo(() => {
    const settings: Loadable<DirectorSettings> = saved !== null ? { status: "ready", data: saved } : loaded;
    return { settings, save, error, reload };
  }, [saved, loaded, save, error, reload]);
}

/**
 * Each provider's model list, and each machine's (`modelSource`: `machine:<id>`), asked for when
 * first wanted and then kept for the page.
 */
export interface ModelLists {
  /** Loading until asked for and answered. */
  get: (source: string) => Loadable<ProviderModels>;
  reload: (source: string) => void;
  /**
   * Asks for every ready provider's list, and every online machine's that offers models (the
   * model dropdown does when it opens).
   */
  wantAll: () => void;
}

/**
 * The models `team`'s keys reach, and the machines `linked` (the account's, and those shared with
 * the team) offer. The open chat's list (`current`) is always wanted; the others once `wantAll`
 * is called. A list is asked for again when its provider's readiness changes (a key saved or
 * removed) or its machine comes online or starts offering models, and on `reload`; until the
 * answer comes, the last one for that team shows.
 */
function useModelLists(
  providers: Loadable<ProviderInfo[]>,
  linked: readonly ModelMachine[],
  current: string | null,
  team: number | null,
): ModelLists {
  const [all, setAll] = useState(false);
  /** By `team:source`, so another team's list never stands in for this one's. */
  const [lists, setLists] = useState<Record<string, Loadable<ProviderModels>>>({});
  const [ticks, setTicks] = useState<Record<string, number>>({});
  /** The request last made for each team and source; answers to earlier ones are dropped. */
  const asked = useRef<Record<string, string>>({});
  const wanted = useMemo(() => {
    if (team === null) return [];
    const known = providers.status === "ready" ? providers.data : [];
    const ids = new Set(
      all
        ? [
            ...known.filter(providerReady).map((p) => p.id),
            ...linked.filter((m) => m.online && m.offers_models).map((m) => `machine:${m.id}`),
          ]
        : [],
    );
    if (current !== null) ids.add(current);
    return [...ids].map((id) => {
      const machineId = sourceMachine(id);
      const machine = linked.find((m) => m.id === machineId);
      const info = known.find((p) => p.id === id);
      const state =
        machineId !== null
          ? `${machine?.online ?? false}:${machine?.offers_models ?? false}`
          : `${info === undefined ? "unknown" : providerReady(info)}`;
      const path =
        machineId !== null
          ? `/machines/${machineId}/models?team=${team}`
          : `/providers/${encodeURIComponent(id)}/models?team=${team}`;
      return { key: `${team}:${id}`, path, request: `${state}:${ticks[id] ?? 0}` };
    });
  }, [providers, linked, current, all, ticks, team]);
  useEffect(() => {
    for (const { key, path, request } of wanted) {
      if (asked.current[key] === request) continue;
      asked.current[key] = request;
      const answer = (value: Loadable<ProviderModels>) => {
        if (asked.current[key] === request) setLists((shown) => ({ ...shown, [key]: value }));
      };
      api<ProviderModels>(path).then(
        (data) => answer({ status: "ready", data }),
        (cause: unknown) => answer({ status: "error", message: errorText(cause) }),
      );
    }
  }, [wanted]);
  const reload = useCallback((id: string) => setTicks((t) => ({ ...t, [id]: (t[id] ?? 0) + 1 })), []);
  const wantAll = useCallback(() => setAll(true), []);
  return useMemo(
    () => ({ get: (id) => lists[`${team}:${id}`] ?? LOADING, reload, wantAll }),
    [lists, reload, wantAll, team],
  );
}

/** A provider is ready when it needs no key or the key it calls with is saved or in the environment. */
export function providerReady(provider: ProviderInfo): boolean {
  if (provider.inference_key === null) return true;
  const key = provider.keys.find((k) => k.name === provider.inference_key);
  return key?.source === "saved" || key?.source === "environment";
}

/**
 * Whether a new chat could start on `provider` with the team whose `providers` these are: a listed
 * one once it's ready. The list leaves out the models on machines, which may run, and Claude Code,
 * Codex and any provider that is off for the team, which can't. True while the list loads.
 */
export function providerRuns(providers: Loadable<ProviderInfo[]>, provider: string): boolean {
  if (providers.status !== "ready") return true;
  const listed = providers.data.find((p) => p.id === provider);
  return listed === undefined ? provider === MACHINE_PROVIDER : providerReady(listed);
}

/** A tool's policy as it applies: unset is allow, or ask for an MCP tool (tools.rs `default_policy`). */
export function policyOf(policies: ToolPolicies, tool: string): Policy {
  return policies[tool] ?? (tool.startsWith(MCP_PREFIX) ? "ask" : "allow");
}

/** What an MCP tool's name and its server's toolset id start with (tools.rs `MCP_PREFIX`). */
export const MCP_PREFIX = "mcp__";

/** The open chat, which the chat page publishes, and what follows it. */
export interface OpenChat {
  view: ChatView | null;
  /** Called by the chat page when it mounts (with its view), changes it, and unmounts (null). */
  setView: (view: ChatView | null) => void;
  /** The open session's context numbers; loading on a draft. */
  context: Loadable<SessionContext>;
  reloadContext: () => void;
  /** The bottom bar's middle, where a docked composer puts its config line. */
  bottomSlot: HTMLElement | null;
  setBottomSlot: (element: HTMLElement | null) => void;
}

/** The account's chats, from the session list stream. */
export interface ChatList {
  sessions: Loadable<Session[]>;
  refreshSessions: () => void;
  /** The chats others shared with the account, newest first (`plans/chat-sharing.md`). */
  shared: Loadable<Session[]>;
  /** How many asks and paused agents wait for you: the Agents page's Needs you (`needsYou`). */
  waiting: number;
}

/** What the daemon offers: models, tools, providers, machines, teams and the Director's settings. */
export interface Catalogs {
  /** What a draft's first message creates the session with unless the draft says otherwise. */
  defaults: Loadable<SessionDefaults>;
  /** The open chat's provider's models (`modelLists`' entry for it). */
  models: Loadable<ProviderModels>;
  reloadModels: () => void;
  /** Every provider's models, for the model dropdown. */
  modelLists: ModelLists;
  /** The models pinned to the top of the model dropdown. */
  pins: Pins;
  tools: Loadable<ToolsetInfo[]>;
  reloadTools: () => void;
  /**
   * The providers and where each of their keys comes from, for the open chat's team (with no chat
   * open, the personal team's).
   */
  providers: Loadable<ProviderInfo[]>;
  reloadProviders: () => void;
  /**
   * Where the account's chats can have folders: whether This computer is offered, and its
   * machines, with whether each is online as of the last load.
   */
  machines: Loadable<MachineList>;
  reloadMachines: () => void;
  /**
   * The machines the open chat (with none open, the personal team) may run its model on: the
   * account's, then those shared with its team (`modelMachines`); loading until the account's
   * are, and without the shared ones while they can't be read.
   */
  modelMachines: Loadable<ModelMachine[]>;
  /** Loads both of those lists again. */
  reloadModelMachines: () => void;
  /** The orgs the account is in, its personal one first, with their members and teams. */
  orgs: Loadable<Org[]>;
  reloadOrgs: () => void;
  /** The teams the account may use (`usableTeams`), its personal team first. */
  teams: Loadable<UsableTeam[]>;
  /** Which models the picker lists. */
  visibility: Visibility;
  /** What every chat with the Director shares: its allowance and tool settings. */
  director: Director;
}

/** The page around the chat. */
export interface Page {
  /** What the settings dialog shows, null while it is closed. */
  settings: SettingsView | null;
  setSettings: (view: SettingsView | null) => void;
  /** Counts the wiki pages saved or deleted here, so the page list (`WikiList`) reloads after each. */
  wikiChanged: number;
  wikiSaved: () => void;
  /**
   * This login was made without a passkey on this device, or with one that waits: it may do all
   * but change security settings (`AuthState.limited`).
   */
  limited: boolean;
}

/** All four, as a test gives them. */
export type ShellState = OpenChat & ChatList & Catalogs & Page;

// Exported for the tests, which give a shell of their own; the app uses `ShellProvider`. Four, so
// a component re-renders only when what it reads changes: a streamed entry changes the open chat,
// not the chat list or the settings dialog.
export const OpenChatContext = createContext<OpenChat | null>(null);
export const ChatListContext = createContext<ChatList | null>(null);
export const CatalogsContext = createContext<Catalogs | null>(null);
export const PageContext = createContext<Page | null>(null);

function need<T>(value: T | null, hook: string): T {
  if (value === null) throw new Error(`${hook} outside <ShellProvider>`);
  return value;
}

export function useOpenChat(): OpenChat {
  return need(useContext(OpenChatContext), "useOpenChat");
}

export function useChatList(): ChatList {
  return need(useContext(ChatListContext), "useChatList");
}

export function useCatalogs(): Catalogs {
  return need(useContext(CatalogsContext), "useCatalogs");
}

export function usePage(): Page {
  return need(useContext(PageContext), "usePage");
}

/** What the signed-in shell shares: the chat list, the catalogs, and the open chat's state. */
export function ShellProvider({ user, limited, children }: { user: User; limited: boolean; children: ReactNode }) {
  const prefs = usePrefs();
  const [view, setView] = useState<ChatView | null>(null);
  const [bottomSlot, setBottomSlot] = useState<HTMLElement | null>(null);
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [wikiChanged, setWikiChanged] = useState(0);
  const wikiSaved = useCallback(() => setWikiChanged((count) => count + 1), []);
  const [sessions, refreshSessions, shared] = useSessions();
  const waiting = useMemo(() => (sessions.status === "ready" ? needsYou(sessions.data) : 0), [sessions]);
  const [defaults] = useLoad<SessionDefaults>("/sessions/defaults");
  const [tools, reloadTools] = useLoad<ToolsetInfo[]>("/tools");
  const [machines, reloadMachines] = useLoad<MachineList>("/machines");
  const [orgs, reloadOrgs] = useLoad<Org[]>("/orgs");
  const teams = useMemo<Loadable<UsableTeam[]>>(
    () => (orgs.status === "ready" ? { status: "ready", data: usableTeams(orgs.data, user.id) } : orgs),
    [orgs, user.id],
  );
  // The catalogs follow the open chat: its team's providers and machines, its provider's models.
  const team = view?.teamId ?? (teams.status === "ready" ? (teams.data[0]?.id ?? null) : null);
  const [providers, reloadProviders] = useLoad<ProviderInfo[]>(team === null ? null : `/providers?team=${team}`);
  const [teamMachines, reloadTeamMachines] = useLoad<TeamMachine[]>(team === null ? null : `/teams/${team}/machines`);
  const visibility = useVisibility();
  const pins = usePins();
  const director = useDirector();

  const usableMachines = useMemo<Loadable<ModelMachine[]>>(() => {
    if (machines.status !== "ready") return machines;
    const shared = teamMachines.status === "ready" ? teamMachines.data : [];
    return { status: "ready", data: modelMachines(machines.data.machines, shared) };
  }, [machines, teamMachines]);
  const reloadModelMachines = useCallback(() => {
    reloadMachines();
    reloadTeamMachines();
  }, [reloadMachines, reloadTeamMachines]);
  // A harness chat's models are its machine's report's, not a provider's list.
  const harness = harnessOf(view?.provider);
  const harnessMachine = view?.machineId ?? null;
  const source =
    view?.provider == null || harness !== undefined ? null : modelSource(view.provider, view.modelMachineId);
  const modelLists = useModelLists(
    providers,
    usableMachines.status === "ready" ? usableMachines.data : NO_MACHINES,
    source,
    team,
  );
  // Kept while its inputs are, so a new view doesn't change the catalogs.
  const models = useMemo(
    () =>
      harness !== undefined
        ? harnessModels(machines, harnessMachine, harness)
        : source === null
          ? LOADING
          : modelLists.get(source),
    [harness, machines, harnessMachine, source, modelLists],
  );
  const reloadModels = useCallback(() => {
    if (source !== null) modelLists.reload(source);
  }, [modelLists, source]);

  // Refetched when the chat changes, when an entry arrives, when a turn starts or ends, when its
  // settings change (a change moves `updated_at`; the model, the reply limit and the tools offered
  // all count), when the toolsets the Director hides change, and when the Config tab, which shows
  // it, is opened.
  const sessionId = view?.session?.id ?? null;
  const watching = prefs.rightOpen && prefs.rightTab === "config";
  const directorHides = director.settings.status === "ready" ? director.settings.data.hidden_toolsets.join() : "";
  const [context, reloadContext] = useLoad<SessionContext>(
    sessionId === null ? null : `/sessions/${sessionId}/context`,
    `${view?.running ?? false}:${view?.lastEntryId ?? 0}:${view?.session?.updated_at ?? ""}:${directorHides}:${watching}`,
  );

  const openChat = useMemo<OpenChat>(
    () => ({ view, setView, context, reloadContext, bottomSlot, setBottomSlot }),
    [view, context, reloadContext, bottomSlot],
  );
  const chatList = useMemo<ChatList>(
    () => ({ sessions, refreshSessions, shared, waiting }),
    [sessions, refreshSessions, shared, waiting],
  );
  const catalogs = useMemo<Catalogs>(
    () => ({
      defaults,
      models,
      reloadModels,
      modelLists,
      pins,
      tools,
      reloadTools,
      providers,
      reloadProviders,
      machines,
      reloadMachines,
      modelMachines: usableMachines,
      reloadModelMachines,
      orgs,
      reloadOrgs,
      teams,
      visibility,
      director,
    }),
    [
      defaults,
      models,
      reloadModels,
      modelLists,
      pins,
      tools,
      reloadTools,
      providers,
      reloadProviders,
      machines,
      reloadMachines,
      usableMachines,
      reloadModelMachines,
      orgs,
      reloadOrgs,
      teams,
      visibility,
      director,
    ],
  );
  const page = useMemo<Page>(
    () => ({ settings, setSettings, wikiChanged, wikiSaved, limited }),
    [settings, wikiChanged, wikiSaved, limited],
  );
  return (
    <PageContext value={page}>
      <ChatListContext value={chatList}>
        <CatalogsContext value={catalogs}>
          <OpenChatContext value={openChat}>{children}</OpenChatContext>
        </CatalogsContext>
      </ChatListContext>
    </PageContext>
  );
}
