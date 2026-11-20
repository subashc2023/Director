import { Eye, PenLine } from "lucide-react";
import { Fragment } from "react";
import type { Policy } from "./bindings/Policy";
import type { ToolsetInfo } from "./bindings/ToolsetInfo";
import { MCP_PREFIX, policyOf, useShell, type ChatView } from "./shell-state";
import { Loaded, type Loadable } from "./load";
import { Switch } from "./switch";
import { ICON_SIZE, toolsetIcon } from "./icons";

const POLICIES: { id: Policy; label: string }[] = [
  { id: "allow", label: "Allow" },
  { id: "ask", label: "Ask" },
  { id: "deny", label: "Deny" },
];

/** The chat's toolsets: the built-in ones, then its machine's MCP servers as last reported. */
export function useToolsets(view: ChatView): Loadable<ToolsetInfo[]> {
  const { tools, machines } = useShell();
  if (tools.status !== "ready") return tools;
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
  return { status: "ready", data: [...tools.data, ...mcp] };
}

/** Shows or hides the toolsets `ids`, leaving the others as they are. */
function setShown(view: ChatView, ids: readonly string[], shown: boolean) {
  const next = new Set(view.hiddenToolsets);
  for (const id of ids) {
    if (shown) next.delete(id);
    else next.add(id);
  }
  view.setConfig({ hiddenToolsets: [...next].sort() });
}

/**
 * Whether every one of the chat's toolsets is shown. A hidden id it doesn't have doesn't count:
 * the Director's settings are shared by chats on other machines, with other MCP servers.
 */
export function allShown(view: ChatView, toolsets: readonly ToolsetInfo[]): boolean {
  const hidden = new Set(view.hiddenToolsets);
  return toolsets.every((toolset) => !hidden.has(toolset.id));
}

/** Shows (on) or hides every toolset, as the corner's Tools switch does. */
export function setAllToolsets(view: ChatView, toolsets: readonly ToolsetInfo[], on: boolean) {
  setShown(
    view,
    toolsets.map((toolset) => toolset.id),
    on,
  );
}

/**
 * Which toolsets the model is offered, and what each tool may do when called (`useToolsets`).
 * The "All tools" row and each toolset's row set everything below them at once; their policy
 * shows no choice while the tools below differ. A toolset of one tool has its picker on the
 * toolset's row only. In a chat with the Director they're the Director's, for every chat; a No
 * memory chat's memory toolsets stay off. Showing or hiding them all is the corner's Tools switch.
 */
export function ToolsTab({ view }: { view: ChatView }) {
  const { reloadTools } = useShell();
  const loaded = useToolsets(view);
  if (loaded.status !== "ready") return <Loaded what="the tools" state={loaded} retry={reloadTools} />;
  const toolsets = loaded.data;
  const hidden = new Set(view.hiddenToolsets);
  const locked = new Set(view.lockedToolsets);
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
        <strong>All tools</strong>
        <PolicyPicker name="policy-all" label="All tools" value={shared(allNames)} onChange={(p) => setPolicy(allNames, p)} />
      </div>
      {toolsets.map((toolset) => {
        const names = toolset.tools.map((tool) => tool.name);
        const Glyph = toolsetIcon(toolset.id);
        return (
          <section key={toolset.id} className="toolset">
            <div className="tool-head">
              <Switch
                checked={!hidden.has(toolset.id) && !locked.has(toolset.id)}
                disabled={locked.has(toolset.id)}
                onChange={(on) => setShown(view, [toolset.id], on)}
              >
                <Glyph size={ICON_SIZE.menu} aria-hidden="true" />
                <strong>{toolset.label}</strong>
                {toolset.id.startsWith(MCP_PREFIX) && <span className="tag">MCP</span>}
                {locked.has(toolset.id) ? (
                  <span className="tag">no memory</span>
                ) : (
                  hidden.has(toolset.id) && <span className="tag">hidden</span>
                )}
              </Switch>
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
                    <span className="switch-label tool-name">
                      <span className="tool-kind" title={tool.writes ? "Writes" : "Reads"}>
                        {tool.writes ? <PenLine size={ICON_SIZE.inline} aria-hidden="true" /> : <Eye size={ICON_SIZE.inline} aria-hidden="true" />}
                        <span className="visually-hidden">{tool.writes ? "writes" : "reads"}</span>
                      </span>
                      <ToolName name={tool.name} />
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

/** A tool's name, which a narrow panel breaks after an underscore rather than anywhere. */
function ToolName({ name }: { name: string }) {
  return (
    <code>
      {name.split("_").map((part, index) => (
        <Fragment key={index}>
          {index > 0 && (
            <>
              _<wbr />
            </>
          )}
          {part}
        </Fragment>
      ))}
    </code>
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
    <div className="segmented compact policy" role="radiogroup" aria-label={`${label}: when the model calls it`}>
      {POLICIES.map((policy) => (
        <label key={policy.id} data-policy={policy.id}>
          <input type="radio" name={name} checked={value === policy.id} onChange={() => onChange(policy.id)} />
          {policy.label}
        </label>
      ))}
    </div>
  );
}
