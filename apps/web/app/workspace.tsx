import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { api } from "./api";
import type { ModelCatalog } from "./bindings/ModelCatalog";
import type { ModelSummary } from "./bindings/ModelSummary";
import type { Policy } from "./bindings/Policy";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { Route } from "./bindings/Route";
import type { Session } from "./bindings/Session";
import type { SessionContext } from "./bindings/SessionContext";
import type { SessionDefaults } from "./bindings/SessionDefaults";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import { errorText } from "./load";
import { usePrefs } from "./prefs";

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
  route: Route;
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
  route?: Route;
  hiddenToolsets?: string[];
  toolPolicies?: ToolPolicies;
}

export const AUTO_ROUTE: Route = { kind: "auto" };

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
  models: Loadable<ModelSummary[]>;
  reloadModels: () => void;
  tools: Loadable<ToolsetInfo[]>;
  reloadTools: () => void;
  /** The providers and where each of their keys comes from. */
  providers: Loadable<ProviderInfo[]>;
  reloadProviders: () => void;
  /** The open session's context numbers; loading on a draft. */
  context: Loadable<SessionContext>;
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
  const [sessions, refreshSessions] = useLoad<Session[]>("/sessions");
  const [defaults] = useLoad<SessionDefaults>("/sessions/defaults");
  const [catalog, reloadModels] = useLoad<ModelCatalog>("/openrouter/models");
  const [tools, reloadTools] = useLoad<ToolsetInfo[]>("/tools");
  const [providers, reloadProviders] = useLoad<ProviderInfo[]>("/providers");

  // Refetched when the chat changes, when an entry arrives, when a turn starts or ends, and when
  // the tab is opened.
  const sessionId = view?.session?.id ?? null;
  const watching = prefs.rightOpen && prefs.rightTab === "context";
  const [context] = useLoad<SessionContext>(
    sessionId === null ? null : `/sessions/${sessionId}/context`,
    `${view?.running ?? false}:${view?.lastEntryId ?? 0}:${watching}`,
  );

  const models = useMemo<Loadable<ModelSummary[]>>(
    () => (catalog.status === "ready" ? { status: "ready", data: catalog.data.models } : catalog),
    [catalog],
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
      context,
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
      context,
      bottomSlot,
    ],
  );
  return <WorkspaceContext value={value}>{children}</WorkspaceContext>;
}
