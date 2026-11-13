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
import type { Effort } from "./bindings/Effort";
import type { ModelVisibility } from "./bindings/ModelVisibility";
import type { Policy } from "./bindings/Policy";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { Session } from "./bindings/Session";
import type { SessionContext } from "./bindings/SessionContext";
import type { SessionDefaults } from "./bindings/SessionDefaults";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import type { VisibilityRule } from "./bindings/VisibilityRule";
import { errorText } from "./load";
import { usePrefs } from "./prefs";
import type { SettingsTab } from "./settings-dialog";

/** A call made for the shell: in flight, answered, or failed with a message to show. */
export type Loadable<T> =
  | { status: "loading" }
  | { status: "ready"; data: T }
  | { status: "error"; message: string };

const LOADING = { status: "loading" } as const;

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
 * The open chat as the shell's right sidebar and the composer's chips see it. The chat page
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
  /** The thinking level picked; null: the model's default. */
  effort: Effort | null;
  /** Most tokens a reply may use; null: the daemon's default (8,192). */
  maxOutputTokens: number | null;
  /** Toolsets the model isn't offered. */
  hiddenToolsets: string[];
  /** Each tool's policy; a tool that isn't in it is allowed. */
  toolPolicies: ToolPolicies;
  running: boolean;
  /** The newest transcript entry's id (0 for none): the context refetches when it changes. */
  lastEntryId: number;
  /** Why the last config change was refused, if it was. */
  configError: string | null;
  /** Changes the fields given; `toolPolicies` is merged into the current ones. */
  setConfig: (patch: ConfigPatch) => void;
}

export type ToolPolicies = { [name in string]: Policy };

export interface ConfigPatch {
  provider?: string;
  model?: string;
  /** null: back to the model's default. */
  effort?: Effort | null;
  /** null: back to the default. */
  maxOutputTokens?: number | null;
  hiddenToolsets?: string[];
  toolPolicies?: ToolPolicies;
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

/** A provider is ready when it needs no key or the key it calls with is saved or in the environment. */
export function providerReady(provider: ProviderInfo): boolean {
  if (provider.inference_key === null) return true;
  const key = provider.keys.find((k) => k.name === provider.inference_key);
  return key?.source === "saved" || key?.source === "environment";
}

/** A tool's policy as it applies: unset is allow. */
export function policyOf(policies: ToolPolicies, tool: string): Policy {
  return policies[tool] ?? "allow";
}

interface Workspace {
  view: ChatView | null;
  /** Called by the chat page when it mounts (with its view), changes it, and unmounts (null). */
  setView: (view: ChatView | null) => void;
  sessions: Loadable<Session[]>;
  refreshSessions: () => void;
  /** What a draft's first message creates the session with unless the draft says otherwise. */
  defaults: Loadable<SessionDefaults>;
  /** The open chat's provider's models; reloads when that provider's readiness changes. */
  models: Loadable<ProviderModels>;
  reloadModels: () => void;
  tools: Loadable<ToolsetInfo[]>;
  reloadTools: () => void;
  /** The providers and where each of their keys comes from. */
  providers: Loadable<ProviderInfo[]>;
  reloadProviders: () => void;
  /** Which models the picker lists. */
  visibility: Visibility;
  /** The open session's context numbers; loading on a draft. */
  context: Loadable<SessionContext>;
  /** The open settings tab, null while the dialog is closed. */
  settings: SettingsTab | null;
  setSettings: (tab: SettingsTab | null) => void;
  /** The bottom bar's middle, where a docked composer puts its config line. */
  bottomSlot: HTMLElement | null;
  setBottomSlot: (element: HTMLElement | null) => void;
}

const WorkspaceContext = createContext<Workspace | null>(null);

export function useWorkspace(): Workspace {
  const workspace = useContext(WorkspaceContext);
  if (workspace === null) throw new Error("useWorkspace outside <WorkspaceProvider>");
  return workspace;
}

/** What the signed-in shell shares: the chat list, the catalogs, and the open chat's state. */
export function WorkspaceProvider({ children }: { children: ReactNode }) {
  const prefs = usePrefs();
  const [view, setView] = useState<ChatView | null>(null);
  const [bottomSlot, setBottomSlot] = useState<HTMLElement | null>(null);
  const [settings, setSettings] = useState<SettingsTab | null>(null);
  const [sessions, refreshSessions] = useLoad<Session[]>("/sessions");
  const [defaults] = useLoad<SessionDefaults>("/sessions/defaults");
  const [tools, reloadTools] = useLoad<ToolsetInfo[]>("/tools");
  const [providers, reloadProviders] = useLoad<ProviderInfo[]>("/providers");
  const visibility = useVisibility();

  const providerId = view?.provider ?? null;
  const providerInfo = providers.status === "ready" ? providers.data.find((p) => p.id === providerId) : undefined;
  const [models, reloadModels] = useLoad<ProviderModels>(
    providerId === null ? null : `/providers/${encodeURIComponent(providerId)}/models`,
    String(providerInfo !== undefined && providerReady(providerInfo)),
  );

  // Refetched when the chat changes, when an entry arrives, when a turn starts or ends, and when
  // the tab is opened.
  const sessionId = view?.session?.id ?? null;
  const watching = prefs.rightOpen && prefs.rightTab === "context";
  const [context] = useLoad<SessionContext>(
    sessionId === null ? null : `/sessions/${sessionId}/context`,
    `${view?.running ?? false}:${view?.lastEntryId ?? 0}:${watching}`,
  );

  const value = useMemo<Workspace>(
    () => ({
      view,
      setView,
      sessions,
      refreshSessions,
      defaults,
      models,
      reloadModels,
      tools,
      reloadTools,
      providers,
      reloadProviders,
      visibility,
      context,
      settings,
      setSettings,
      bottomSlot,
      setBottomSlot,
    }),
    [
      view,
      sessions,
      refreshSessions,
      defaults,
      models,
      reloadModels,
      tools,
      reloadTools,
      providers,
      reloadProviders,
      visibility,
      context,
      settings,
      bottomSlot,
    ],
  );
  return <WorkspaceContext value={value}>{children}</WorkspaceContext>;
}
