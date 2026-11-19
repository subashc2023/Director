import type { ReactNode } from "react";
import type { Policy } from "./bindings/Policy";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import { MCP_PREFIX, policyOf, useShell, type ChatView } from "./shell-state";
import { Pending } from "./pending";

const POLICIES: { id: Policy; label: string }[] = [
  { id: "allow", label: "Allow" },
  { id: "ask", label: "Ask" },
  { id: "deny", label: "Deny" },
];

/**
 * Which toolsets the model is offered, and what each tool may do when called: the built-in ones,
 * then the MCP servers' on the chat's machine, as it last reported them. The "All tools" row and
 * each toolset's row set everything below them at once; their policy shows no choice while the
 * tools below differ. A toolset of one tool has its picker on the toolset's row only. In a chat
 * with the Director they're the Director's, for every chat; a No memory chat's memory toolsets
 * stay off.
 */
export function ToolsTab({ view }: { view: ChatView }) {
  const { tools, reloadTools, machines } = useShell();
  if (tools.status !== "ready") return <Pending what="the tools" state={tools} retry={reloadTools} />;
  const machine =
    machines.status === "ready" ? machines.data.machines.find((m) => m.id === view.machineId) : undefined;
  const mcp: ToolsetInfo[] = (machine?.mcp ?? [])
    .filter((server) => server.tools.length > 0)
    .map((server) => ({
      id: `${MCP_PREFIX}${server.name}`,
      label: server.name,
      needs_folder: false,
      hirers_only: false,
      directors_only: false,
      // An MCP tool may do anything; the model's description of it isn't UI copy.
      tools: server.tools.map((name) => ({ name, summary: "", writes: true })),
    }));
  const toolsets = [...tools.data, ...mcp];
  const hidden = new Set(view.hiddenToolsets);
  const locked = new Set(view.lockedToolsets);
  const setShown = (ids: string[], shown: boolean) => {
    const next = new Set(hidden);
    for (const id of ids) {
      if (shown) next.delete(id);
      else next.add(id);
    }
    view.setConfig({ hiddenToolsets: [...next].sort() });
  };
  const setPolicy = (names: string[], policy: Policy) =>
    view.setConfig({ toolPolicies: Object.fromEntries(names.map((name) => [name, policy])) });
  const shared = (names: string[]): Policy | null => {
    const policies = new Set(names.map((name) => policyOf(view.toolPolicies, name)));
    return policies.size === 1 ? ([...policies][0] ?? null) : null;
  };
  const allNames = toolsets.flatMap((toolset) => toolset.tools.map((tool) => tool.name));
  return (
    <>
      {view.configError && (
        <p role="alert" className="error">
          {view.configError}
        </p>
      )}
      {view.sharedTools && <p className="muted small">For every chat with the Director.</p>}
      <div className="tool-head all">
        <ToolSwitch checked={hidden.size === 0} onChange={(on) => setShown(toolsets.map((t) => t.id), on)}>
          <strong>All tools</strong>
        </ToolSwitch>
        <PolicyPicker name="policy-all" label="All tools" value={shared(allNames)} onChange={(p) => setPolicy(allNames, p)} />
      </div>
      {toolsets.map((toolset) => {
        const names = toolset.tools.map((tool) => tool.name);
        return (
          <section key={toolset.id} className="toolset">
            <div className="tool-head">
              <ToolSwitch
                checked={!hidden.has(toolset.id) && !locked.has(toolset.id)}
                disabled={locked.has(toolset.id)}
                onChange={(on) => setShown([toolset.id], on)}
              >
                <strong>{toolset.label}</strong>
                {toolset.id.startsWith(MCP_PREFIX) && <span className="tag">MCP</span>}
                {locked.has(toolset.id) ? (
                  <span className="tag">no memory</span>
                ) : (
                  hidden.has(toolset.id) && <span className="tag">hidden</span>
                )}
              </ToolSwitch>
              <PolicyPicker
                name={`policy-set-${toolset.id}`}
                label={toolset.label}
                value={shared(names)}
                onChange={(p) => setPolicy(names, p)}
              />
            </div>
            <ul className="tool-list">
              {toolset.tools.map((tool) => (
                <li key={tool.name}>
                  <div className="tool-head">
                    <span className="switch-label">
                      <code>{tool.name}</code>
                      <span className="tag">{tool.writes ? "writes" : "reads"}</span>
                    </span>
                    {toolset.tools.length > 1 && (
                      <PolicyPicker
                        name={`policy-${tool.name}`}
                        label={tool.name}
                        value={policyOf(view.toolPolicies, tool.name)}
                        onChange={(p) => setPolicy([tool.name], p)}
                      />
                    )}
                  </div>
                  {tool.summary && <p className="muted small">{tool.summary}</p>}
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </>
  );
}

/** Allow / ask / deny as one radio group; `value` null selects none (the tools below differ). */
function PolicyPicker({
  name,
  label,
  value,
  onChange,
}: {
  name: string;
  label: string;
  value: Policy | null;
  onChange: (policy: Policy) => void;
}) {
  return (
    <div className="segmented compact" role="radiogroup" aria-label={`${label}: when the model calls it`}>
      {POLICIES.map((policy) => (
        <label key={policy.id}>
          <input type="radio" name={name} checked={value === policy.id} onChange={() => onChange(policy.id)} />
          {policy.label}
        </label>
      ))}
    </div>
  );
}

function ToolSwitch({
  checked,
  disabled = false,
  onChange,
  children,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="switch">
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="track" aria-hidden="true" />
      <span className="switch-label">{children}</span>
    </label>
  );
}
