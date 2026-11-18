import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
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
import { errorText } from "./load";
import { modelMachines, modelSource, sourceMachine, type ModelMachine } from "./model-picker";
import { usePrefs } from "./prefs";
import type { SettingsTab } from "./settings-dialog";
import { usableTeams, type UsableTeam } from "./teams";

/** A call made for the shell: in flight, answered, or failed with a message to show. */
export type Loadable<T> =
  | { status: "loading" }
  | { status: "ready"; data: T }
  | { status: "error"; message: string };

const LOADING = { status: "loading" } as const;
/** One empty list, so a hook that depends on the machines doesn't rerun for a new one each render. */
const NO_MACHINES: readonly ModelMachine[] = [];

/**
 * GET `path` when the component mounts, when `path` or `key` change, and when the returned
 * function is called. Each answer replaces the last; a reload keeps showing the old one until
 * the new one arrives, so a refresh doesn't flash. `path` null makes no call.
 */
export function useLoad<T>(path: string | null, key = ""): [Loadable<T>, () => void] {
  const [result, setResult] = useState<{ path: string; value: Loadable<T> } | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (path === null) return;
    let cancelled = false;
    api<T>(path).then(
      (data) => {
        if (!cancelled) setResult({ path, value: { status: "ready", data } });
      },
      (cause: unknown) => {
        if (!cancelled) setResult({ path, value: { status: "error", message: errorText(cause) } });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [path, key, tick]);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  return [result !== null && result.path === path ? result.value : LOADING, reload];
}

/**
 * The account's chats, from the session list stream (`GET /api/sessions/events`): the whole list
 * at once, and again whenever it changes, such as an agent's turn starting with nobody on its
 * page. EventSource reconnects by itself after a drop, and after the daemon ends the stream with
 * `renew`, as it does every so often so a sign-out ends it. When the stream is refused (signed
 * out, or a proxy whose daemon is down), a plain read says which (a 401 goes to sign in) and a
 * new stream opens a second later. `refresh` reads the list now, after this tab changed it; its
 * answer is dropped if the stream sent a list after it was asked.
 */
function useSessions(): [Loadable<Session[]>, () => void] {
  const [sessions, setSessions] = useState<Loadable<Session[]>>(LOADING);
  const [reconnects, setReconnects] = useState(0);
  /** Bumped by each list the stream sends, so an older read can't replace it. */
  const sent = useRef(0);
  useEffect(() => {
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const source = new EventSource("/api/sessions/events");
    source.addEventListener("sessions", (event: MessageEvent<string>) => {
      sent.current += 1;
      setSessions({ status: "ready", data: JSON.parse(event.data) as Session[] });
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED) return;
      api<Session[]>("/sessions")
        .then(
          (data) => {
            if (!cancelled) setSessions({ status: "ready", data });
          },
          (cause: unknown) => {
            if (!cancelled) setSessions({ status: "error", message: errorText(cause) });
          },
        )
        .finally(() => {
          if (!cancelled) retry = setTimeout(() => setReconnects((n) => n + 1), 1000);
        });
    };
    return () => {
      cancelled = true;
      clearTimeout(retry);
      source.close();
    };
  }, [reconnects]);
  const refresh = useCallback(() => {
    const asked = sent.current;
    api<Session[]>("/sessions").then(
      (data) => {
        if (sent.current === asked) setSessions({ status: "ready", data });
      },
      (cause: unknown) => {
        if (sent.current === asked) setSessions({ status: "error", message: errorText(cause) });
      },
    );
  }, []);
  return [sessions, refresh];
}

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
   * Most tokens a reply may use; null: the daemon's default (8,192). Set with the model, to the
   * model's own limit (`pickConfig`).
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
}

function useVisibility(): Visibility {
  const [loaded, reload] = useLoad<ModelVisibility>("/models/visibility");
  const [saved, setSaved] = useState<VisibilityRule[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const queue = useRef(Promise.resolve());
  const save = useCallback(
    (rules: VisibilityRule[]) => {
      setSaved(rules);
      setError(null);
      queue.current = queue.current.then(async () => {
        try {
          await api<ModelVisibility>("/models/visibility", json("PUT", { rules }));
        } catch (cause) {
          setError(errorText(cause));
          setSaved(null);
          reload();
        }
      });
    },
    [reload],
  );
  return useMemo(() => {
    const rules: Loadable<VisibilityRule[]> =
      saved !== null
        ? { status: "ready", data: saved }
        : loaded.status === "ready"
          ? { status: "ready", data: loaded.data.rules }
          : loaded;
    return { rules, save, error };
  }, [saved, loaded, save, error]);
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

/** As `useVisibility`, for the pins. */
function usePins(): Pins {
  const [loaded, reload] = useLoad<ModelPins>("/models/pins");
  const [saved, setSaved] = useState<ModelPin[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const queue = useRef(Promise.resolve());
  const save = useCallback(
    (pins: ModelPin[]) => {
      setSaved(pins);
      setError(null);
      queue.current = queue.current.then(async () => {
        try {
          await api<ModelPins>("/models/pins", json("PUT", { pins }));
        } catch (cause) {
          setError(errorText(cause));
          setSaved(null);
          reload();
        }
      });
    },
    [reload],
  );
  return useMemo(() => {
    const pins: Loadable<ModelPin[]> =
      saved !== null
        ? { status: "ready", data: saved }
        : loaded.status === "ready"
          ? { status: "ready", data: loaded.data.pins }
          : loaded;
    return { pins, save, error };
  }, [saved, loaded, save, error]);
}

/** The account's Director: what every chat with it shares (`/api/director`). */
export interface Director {
  /** The settings in force; saved ones show at once, before the daemon has answered. */
  settings: Loadable<DirectorSettings>;
  /** Changes the fields given; policies merge into the current ones. Saves go out in order. */
  save: (update: DirectorUpdate) => void;
  /** Why the last save was refused, if it was; the settings are then the daemon's. */
  error: string | null;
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
    return { settings, save, error };
  }, [saved, loaded, save, error]);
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

/** A tool's policy as it applies: unset is allow, or ask for an MCP tool (tools.rs `default_policy`). */
export function policyOf(policies: ToolPolicies, tool: string): Policy {
  return policies[tool] ?? (tool.startsWith(MCP_PREFIX) ? "ask" : "allow");
}

/** What an MCP tool's name and its server's toolset id start with (tools.rs `MCP_PREFIX`). */
export const MCP_PREFIX = "mcp__";

interface ShellState {
  view: ChatView | null;
  /** Called by the chat page when it mounts (with its view), changes it, and unmounts (null). */
  setView: (view: ChatView | null) => void;
  sessions: Loadable<Session[]>;
  refreshSessions: () => void;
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
  /** The open session's context numbers; loading on a draft. */
  context: Loadable<SessionContext>;
  /** The open settings tab, null while the dialog is closed. */
  settings: SettingsTab | null;
  setSettings: (tab: SettingsTab | null) => void;
  /** The bottom bar's middle, where a docked composer puts its config line. */
  bottomSlot: HTMLElement | null;
  setBottomSlot: (element: HTMLElement | null) => void;
  /** Counts the wiki pages saved or deleted here, so the page list (`WikiList`) reloads after each. */
  wikiChanged: number;
  wikiSaved: () => void;
}

const ShellContext = createContext<ShellState | null>(null);

export function useShell(): ShellState {
  const shell = useContext(ShellContext);
  if (shell === null) throw new Error("useShell outside <ShellProvider>");
  return shell;
}

/** What the signed-in shell shares: the chat list, the catalogs, and the open chat's state. */
export function ShellProvider({ user, children }: { user: User; children: ReactNode }) {
  const prefs = usePrefs();
  const [view, setView] = useState<ChatView | null>(null);
  const [bottomSlot, setBottomSlot] = useState<HTMLElement | null>(null);
  const [settings, setSettings] = useState<SettingsTab | null>(null);
  const [wikiChanged, setWikiChanged] = useState(0);
  const wikiSaved = useCallback(() => setWikiChanged((count) => count + 1), []);
  const [sessions, refreshSessions] = useSessions();
  const [defaults] = useLoad<SessionDefaults>("/sessions/defaults");
  const [tools, reloadTools] = useLoad<ToolsetInfo[]>("/tools");
  const [machines, reloadMachines] = useLoad<MachineList>("/machines");
  const [orgs, reloadOrgs] = useLoad<Org[]>("/orgs");
  const teams = useMemo<Loadable<UsableTeam[]>>(
    () => (orgs.status === "ready" ? { status: "ready", data: usableTeams(orgs.data, user.id) } : orgs),
    [orgs, user.id],
  );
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
  const source =
    view?.provider == null || harness !== undefined ? null : modelSource(view.provider, view.modelMachineId);
  const modelLists = useModelLists(
    providers,
    usableMachines.status === "ready" ? usableMachines.data : NO_MACHINES,
    source,
    team,
  );
  const models =
    harness !== undefined
      ? harnessModels(machines, view?.machineId ?? null, harness)
      : source === null
        ? LOADING
        : modelLists.get(source);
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
  const [context] = useLoad<SessionContext>(
    sessionId === null ? null : `/sessions/${sessionId}/context`,
    `${view?.running ?? false}:${view?.lastEntryId ?? 0}:${view?.session?.updated_at ?? ""}:${directorHides}:${watching}`,
  );

  const value = useMemo<ShellState>(
    () => ({
      view,
      setView,
      sessions,
      refreshSessions,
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
      context,
      settings,
      setSettings,
      bottomSlot,
      setBottomSlot,
      wikiChanged,
      wikiSaved,
    }),
    [
      view,
      sessions,
      refreshSessions,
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
      context,
      settings,
      bottomSlot,
      wikiChanged,
      wikiSaved,
    ],
  );
  return <ShellContext value={value}>{children}</ShellContext>;
}
