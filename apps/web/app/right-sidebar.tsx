import { Gauge, PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { useEffect, useRef, type ReactNode } from "react";
import type { ModelCall } from "./bindings/ModelCall";
import type { ModelSummary } from "./bindings/ModelSummary";
import type { SessionContext } from "./bindings/SessionContext";
import { contextUsage, usageLabel } from "./context-usage";
import { compactTokens } from "./format";
import { formatCost } from "./money";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { formatDateTime, formatPrice, formatTokens } from "./usage";
import { useWorkspace, type ChatView, type Loadable } from "./workspace";

const TABS: { id: RightTab; label: string; icon: typeof Gauge }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "context", label: "Context", icon: Gauge },
  { id: "tools", label: "Tools", icon: Wrench },
];

/** The top-right corner while the sidebar is open: the active tab's name. */
export function RightTitle() {
  const { rightTab } = usePrefs();
  return <span className="corner-title">{TABS.find((tab) => tab.id === rightTab)?.label}</span>;
}

/**
 * The right sidebar: a strip of square tabs and the toggle, then the active tab. Collapsed, the
 * strip is a column topped by the toggle; expanded, a row under the top bar ending in it. Either
 * way the toggle is the square at the window's right edge, just under the corner.
 */
export function RightSidebar() {
  const { rightOpen, rightTab } = usePrefs();
  const toggle = (
    <button
      type="button"
      className="square"
      aria-label={rightOpen ? "Collapse the session panel" : "Expand the session panel"}
      title={rightOpen ? "Collapse" : "Expand"}
      aria-expanded={rightOpen}
      aria-controls="right-sidebar"
      onClick={() => (rightOpen ? setPrefs({ rightOpen: false }) : openRight(rightTab))}
    >
      {rightOpen ? <PanelRightClose size={22} aria-hidden="true" /> : <PanelRightOpen size={22} aria-hidden="true" />}
    </button>
  );
  const tabs = TABS.map((tab) => {
    const Icon = tab.icon;
    return (
      <button
        key={tab.id}
        type="button"
        className="square"
        aria-label={tab.label}
        aria-current={rightOpen && tab.id === rightTab ? "true" : undefined}
        title={tab.label}
        onClick={() => openRight(tab.id)}
      >
        <Icon size={22} aria-hidden="true" />
      </button>
    );
  });
  return (
    <>
      <div className="strip" role="toolbar" aria-label="Session panel">
        {rightOpen ? (
          <>
            {tabs}
            <span className="strip-gap" />
            {toggle}
          </>
        ) : (
          <>
            {toggle}
            {tabs}
          </>
        )}
      </div>
      {rightOpen && <RightPanel tab={rightTab} />}
    </>
  );
}

function RightPanel({ tab }: { tab: RightTab }) {
  const { view } = useWorkspace();
  if (view === null) return <p className="panel muted">No chat open.</p>;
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
  if (state.status === "loading") return <p className="muted">Loading…</p>;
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
      {current && <ModelFacts model={current} />}
      {view.session !== null && (
        <>
          <h2>Session</h2>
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
        </>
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
      {/* Only models that can call tools. */}
      <datalist id="tool-models">
        {models
          .filter((m) => m.supports_tools)
          .map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
            </option>
          ))}
      </datalist>
      <p className="muted small">Applies from the next call.</p>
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
        <dt>Input / output, per 1M tokens</dt>
        <dd>
          {formatPrice(model.prices.prompt)} / {formatPrice(model.prices.completion)}
        </dd>
      </div>
    </dl>
  );
}

function ContextTab({ view }: { view: ChatView }) {
  const { context, models } = useWorkspace();
  if (view.session === null) return <p className="muted">Starts with the first message.</p>;
  if (context.status !== "ready") return <Pending what="the context" state={context} />;
  return (
    <>
      <Window context={context.data} models={models.status === "ready" ? models.data : null} />
      <Calls context={context.data} />
    </>
  );
}

/** " · 62% cached": the share of `prompt` tokens read from the cache; empty when it is 0 or unknown. */
function cachedNote(cached: number | null, prompt: number | null): string {
  if (cached === null || cached === 0 || prompt === null || prompt === 0) return "";
  return ` · ${Math.round((cached / prompt) * 100)}% cached`;
}

/** Exact up to 99,999, then "123k": the calls table's columns stay narrow. */
function callTokens(count: number | null): string {
  if (count === null) return "–";
  return count < 100_000 ? count.toLocaleString("en-US") : compactTokens(count);
}

function Window({ context, models }: { context: SessionContext; models: ModelSummary[] | null }) {
  const usage = contextUsage(context, models);
  const rows: { key: string; label: string; tokens: number }[] = [
    { key: "system", label: "System prompt", tokens: context.system_prompt_tokens },
    { key: "tools", label: "Tool definitions", tokens: context.tool_tokens },
    { key: "messages", label: "Messages", tokens: context.message_tokens },
    { key: "reserve", label: "Output reserve", tokens: context.output_reserve_tokens },
  ];
  return (
    <>
      <h2>Context window</h2>
      <p>
        <strong>{usageLabel(usage)} used</strong>
        {usage.length !== null && (
          <span className="muted">
            {" "}
            · {compactTokens(usage.used)} / {compactTokens(usage.length)}
          </span>
        )}
      </p>
      {usage.length !== null && (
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
    </>
  );
}

function share(tokens: number, length: number | null): string {
  if (length === null || length === 0) return "";
  const percent = (tokens / length) * 100;
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${percent.toFixed(1)}%`;
}

/** The session's totals, then every model call, newest first. */
function Calls({ context }: { context: SessionContext }) {
  const { calls, spend } = context;
  if (spend.model_calls === 0) return null;
  const unpriced =
    spend.unpriced_calls === 0
      ? undefined
      : `${spend.unpriced_calls} ${spend.unpriced_calls === 1 ? "call" : "calls"} reported no cost`;
  return (
    <>
      <h2>Calls</h2>
      <table className="rows calls">
        <thead>
          <tr>
            <th scope="col">
              <span className="visually-hidden">Step</span>
            </th>
            <th scope="col" className="num">
              In
            </th>
            <th scope="col" className="num">
              Out
            </th>
            <th scope="col" className="num">
              Cost
            </th>
          </tr>
        </thead>
        <tbody>
          <tr className="total">
            <th scope="row">
              Total ({spend.model_calls} {spend.model_calls === 1 ? "call" : "calls"})
              {/* Calls that didn't report their cache count as 0 here, so 0 means unknown. */}
              <span className="muted">{cachedNote(spend.cached_tokens, spend.prompt_tokens)}</span>
            </th>
            <td className="num">{callTokens(spend.prompt_tokens)}</td>
            <td className="num">{callTokens(spend.completion_tokens)}</td>
            <td className="num" title={unpriced}>
              {unpriced !== undefined && "≥"}
              {formatCost(spend.total)}
            </td>
          </tr>
          {calls.map((call) => (
            <CallRow key={call.id} call={call} />
          ))}
        </tbody>
      </table>
      {calls.length < spend.model_calls && (
        <p className="muted small">
          Latest {calls.length} of {spend.model_calls}.
        </p>
      )}
    </>
  );
}

function CallRow({ call }: { call: ModelCall }) {
  return (
    <tr title={`${call.model} · ${formatDateTime(call.created_at)}`}>
      <th scope="row">
        {call.tools.length === 0 ? "Reply" : call.tools.join(", ")}
        <span className="muted">{cachedNote(call.cached_tokens, call.prompt_tokens)}</span>
      </th>
      <td className="num">{callTokens(call.prompt_tokens)}</td>
      <td className="num">{callTokens(call.completion_tokens)}</td>
      <td className="num" title={call.cost === null ? "Cost not reported" : undefined}>
        {call.cost === null ? "–" : formatCost(call.cost)}
      </td>
    </tr>
  );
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
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      <ul className="tool-list">
        {tools.data.map((tool) => (
          <li key={tool.name}>
            <ToolSwitch checked={!disabled.has(tool.name)} onChange={(on) => toggle(tool.name, on)}>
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
      <input type="checkbox" role="switch" checked={checked} onChange={(event) => onChange(event.target.checked)} />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
