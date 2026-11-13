import { Gauge, PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { useEffect, useRef, type ReactNode } from "react";
import type { ModelSummary } from "./bindings/ModelSummary";
import type { SessionContext } from "./bindings/SessionContext";
import { contextUsage, usageLabel } from "./context-usage";
import { compactTokens } from "./format";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { formatUsd } from "./money";
import { formatDateTime, formatPrice, formatTokens } from "./usage";
import { useWorkspace, type ChatView, type Loadable } from "./workspace";

const TABS: { id: RightTab; label: string; icon: typeof Gauge }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "context", label: "Context", icon: Gauge },
  { id: "tools", label: "Tools", icon: Wrench },
];

/** The top-right corner: the expand button, or when open the tabs (the active one named). */
export function RightHeader() {
  const { rightOpen, rightTab } = usePrefs();
  const toggle = (
    <button
      type="button"
      className="icon-btn"
      aria-label={rightOpen ? "Collapse the session panel" : "Expand the session panel"}
      aria-expanded={rightOpen}
      aria-controls="right-sidebar"
      onClick={() => (rightOpen ? setPrefs({ rightOpen: false }) : openRight(rightTab))}
    >
      {rightOpen ? <PanelRightClose size={18} aria-hidden="true" /> : <PanelRightOpen size={18} aria-hidden="true" />}
    </button>
  );
  if (!rightOpen) return toggle;
  return (
    <>
      <div className="tabs-row">
        {TABS.map((tab) => (
          <TabButton key={tab.id} tab={tab} active={tab.id === rightTab} named />
        ))}
      </div>
      {toggle}
    </>
  );
}

function TabButton({ tab, active, named }: { tab: (typeof TABS)[number]; active: boolean; named: boolean }) {
  const Icon = tab.icon;
  return (
    <button
      type="button"
      className="tab"
      aria-current={active ? "true" : undefined}
      aria-label={named && active ? undefined : tab.label}
      title={tab.label}
      onClick={() => openRight(tab.id)}
    >
      <Icon size={16} aria-hidden="true" />
      {named && active && <span>{tab.label}</span>}
    </button>
  );
}

/** The right sidebar's body: a column of tab icons when collapsed, else the active tab. */
export function RightBody() {
  const { rightOpen, rightTab } = usePrefs();
  if (!rightOpen) {
    return (
      <div className="tabs-col">
        {TABS.map((tab) => (
          <TabButton key={tab.id} tab={tab} active={false} named={false} />
        ))}
      </div>
    );
  }
  return <RightPanel tab={rightTab} />;
}

function RightPanel({ tab }: { tab: RightTab }) {
  const { view } = useWorkspace();
  if (view === null) {
    return <p className="panel muted">Open a chat to see its config, context and tools.</p>;
  }
  return (
    <div className="panel" role="region" aria-label={TABS.find((t) => t.id === tab)?.label}>
      {tab === "config" && <ConfigTab view={view} />}
      {tab === "context" && <ContextTab view={view} />}
      {tab === "tools" && <ToolsTab view={view} />}
    </div>
  );
}

/** A loading line, or an error with a Retry, for a call the panel depends on. */
function Pending({ what, state, retry }: { what: string; state: Loadable<unknown>; retry?: () => void }) {
  if (state.status === "loading") return <p className="muted">Loading {what}…</p>;
  if (state.status !== "error") return null;
  return (
    <div>
      <p role="alert" className="error">
        Couldn't load {what}: {state.message}
      </p>
      {retry && (
        <button type="button" onClick={retry}>
          Retry
        </button>
      )}
    </div>
  );
}

function ConfigTab({ view }: { view: ChatView }) {
  const { models, reloadModels } = useWorkspace();
  const list = models.status === "ready" ? models.data : [];
  const current = view.model === null ? undefined : list.find((model) => model.id === view.model);
  return (
    <>
      <h2>Model</h2>
      <ModelInput key={view.model ?? ""} view={view} models={list} />
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      <Pending what="the model list" state={models} retry={reloadModels} />
      {view.model === null && (
        <p className="muted">No model picked: the first message uses the Director's default.</p>
      )}
      {current && <ModelFacts model={current} />}
      <h2>Session</h2>
      {view.session === null ? (
        <p className="muted">Created with your first message.</p>
      ) : (
        <dl className="facts stacked">
          <div>
            <dt>Title</dt>
            <dd>{view.session.title}</dd>
          </div>
          <div>
            <dt>Created</dt>
            <dd>{formatDateTime(view.session.created_at)}</dd>
          </div>
        </dl>
      )}
    </>
  );
}

/**
 * Uncontrolled, and remounted when the model changes. It commits on the native `change` event
 * (Enter, leaving the field, or picking from the list), not per keystroke, since typing a
 * prefix of one model id must not switch to another.
 */
function ModelInput({ view, models }: { view: ChatView; models: ModelSummary[] }) {
  const input = useRef<HTMLInputElement>(null);
  const setModel = view.setModel;
  const model = view.model;
  useEffect(() => {
    const element = input.current;
    if (element === null) return;
    const commit = () => {
      const value = element.value.trim();
      if (value === "") element.value = model ?? "";
      else if (value !== model) setModel(value);
    };
    element.addEventListener("change", commit);
    return () => element.removeEventListener("change", commit);
  }, [model, setModel]);
  return (
    <>
      <input
        ref={input}
        className="wide-input"
        list="tool-models"
        aria-label="Model"
        placeholder="author/model"
        defaultValue={model ?? ""}
        autoComplete="off"
        spellCheck={false}
      />
      <datalist id="tool-models">
        {models
          .filter((m) => m.supports_tools)
          .map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
            </option>
          ))}
      </datalist>
      <p className="muted">Models that can call tools. A change applies from the next model call.</p>
    </>
  );
}

function ModelFacts({ model }: { model: ModelSummary }) {
  return (
    <dl className="facts stacked">
      <div>
        <dt>Name</dt>
        <dd>{model.name}</dd>
      </div>
      <div>
        <dt>Context</dt>
        <dd>{formatTokens(model.context_length)} tokens</dd>
      </div>
      <div>
        <dt>Input, per million tokens</dt>
        <dd>{formatPrice(model.prices.prompt)}</dd>
      </div>
      <div>
        <dt>Output, per million tokens</dt>
        <dd>{formatPrice(model.prices.completion)}</dd>
      </div>
    </dl>
  );
}

function ContextTab({ view }: { view: ChatView }) {
  const { context, models } = useWorkspace();
  if (view.session === null) return <p className="muted">Context starts after the first message.</p>;
  if (context.status !== "ready") return <Pending what="the context" state={context} />;
  return (
    <ContextBreakdown context={context.data} models={models.status === "ready" ? models.data : null} />
  );
}

function ContextBreakdown({ context, models }: { context: SessionContext; models: ModelSummary[] | null }) {
  const usage = contextUsage(context, models);
  const rows: { key: string; label: string; tokens: number }[] = [
    { key: "system", label: "System prompt", tokens: context.system_prompt_tokens },
    { key: "tools", label: "Tool definitions", tokens: context.tool_tokens },
    { key: "messages", label: "Messages", tokens: context.message_tokens },
    { key: "reserve", label: "Output reserve", tokens: context.output_reserve_tokens },
  ];
  const { spend } = context;
  return (
    <>
      <h2>Context</h2>
      <p>
        <strong>{usageLabel(usage)} used</strong>
        {usage.length !== null && (
          <span className="muted">
            {" "}
            · {compactTokens(usage.used)} / {compactTokens(usage.length)}
          </span>
        )}
      </p>
      {usage.length === null ? (
        <p className="muted">This model isn't in the catalog, so its window size is unknown.</p>
      ) : (
        <div
          className="meter"
          role="img"
          aria-label={`${usageLabel(usage)} of the ${compactTokens(usage.length)} token window used`}
        >
          {rows.map((row) => (
            <span
              key={row.key}
              className={`seg seg-${row.key}`}
              style={{ width: `${Math.min(100, (row.tokens / (usage.length ?? 1)) * 100)}%` }}
            />
          ))}
        </div>
      )}
      <table className="rows">
        <tbody>
          {rows.map((row) => (
            <tr key={row.key}>
              <th scope="row">
                <span className={`swatch seg-${row.key}`} aria-hidden="true" />
                {row.label}
              </th>
              <td className="num">{compactTokens(row.tokens)}</td>
              <td className="num muted">{share(row.tokens, usage.length)}</td>
            </tr>
          ))}
          {usage.free !== null && (
            <tr>
              <th scope="row">
                <span className="swatch" aria-hidden="true" />
                Free space
              </th>
              <td className="num">{compactTokens(usage.free)}</td>
              <td className="num muted">{share(usage.free, usage.length)}</td>
            </tr>
          )}
        </tbody>
      </table>
      <p className="muted small">
        The system prompt, tool definitions and output reserve are estimates (characters ÷ 4). The
        model sees at most about {compactTokens(context.message_budget_tokens)} tokens of conversation:
        older turns drop out.
      </p>
      <h2>Spend</h2>
      <dl className="facts stacked">
        <div>
          <dt>This session</dt>
          <dd className="strong">{formatUsd(spend.total)}</dd>
        </div>
        <div>
          <dt>Model calls</dt>
          <dd>
            {spend.model_calls}
            {spend.unpriced_calls > 0 && ` (${spend.unpriced_calls} without a reported cost)`}
          </dd>
        </div>
        <div>
          <dt>Tokens</dt>
          <dd>
            {spend.prompt_tokens.toLocaleString()} in, {spend.completion_tokens.toLocaleString()} out
          </dd>
        </div>
      </dl>
    </>
  );
}

function share(tokens: number, length: number | null): string {
  if (length === null || length === 0) return "";
  const percent = (tokens / length) * 100;
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${percent.toFixed(1)}%`;
}

function ToolsTab({ view }: { view: ChatView }) {
  const { tools, reloadTools } = useWorkspace();
  if (tools.status !== "ready") return <Pending what="the tools" state={tools} retry={reloadTools} />;
  const disabled = new Set(view.disabledTools);
  const toggle = (name: string, on: boolean) => {
    const next = new Set(disabled);
    if (on) next.delete(name);
    else next.add(name);
    view.setDisabledTools([...next]);
  };
  return (
    <>
      <h2>Tools</h2>
      <p className="muted">A tool that is off isn't offered to the model.</p>
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      <ul className="tool-list">
        {tools.data.map((tool) => (
          <li key={tool.name}>
            <ToolSwitch
              checked={!disabled.has(tool.name)}
              onChange={(on) => toggle(tool.name, on)}
            >
              <code>{tool.name}</code>
              <span className="tag">{tool.writes ? "writes" : "reads"}</span>
            </ToolSwitch>
            <p className="muted small">{tool.description}</p>
          </li>
        ))}
      </ul>
    </>
  );
}

function ToolSwitch({
  checked,
  onChange,
  children,
}: {
  checked: boolean;
  onChange: (on: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="switch">
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
