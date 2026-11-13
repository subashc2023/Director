import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ProviderModel } from "./bindings/ProviderModel";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { VisibilityRule } from "./bindings/VisibilityRule";
import { EstimateInfo } from "./estimate-info";
import { isShown, setScope, tri, type Scope, type Tri } from "./model-visibility";
import { formatPrice } from "./usage";
import { providerReady, useLoad, useWorkspace } from "./workspace";

/**
 * The Models tab: which models the model picker lists, as a tree of checkboxes per provider
 * (provider, then group on OpenRouter, then family, then model). Ticking a node shows everything
 * below it and unticking hides it; the rules are the account's, saved on each change.
 */
export function ModelSettings() {
  const { providers, reloadProviders, setSettings, visibility } = useWorkspace();
  if (providers.status === "loading") return <p className="muted">Loading…</p>;
  if (providers.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load the providers: {providers.message}
        </p>
        <button type="button" onClick={reloadProviders}>
          Retry
        </button>
      </div>
    );
  }
  const { rules } = visibility;
  return (
    <>
      <p className="muted small">Hidden models stay out of the model picker. A chat keeps the model it already uses.</p>
      {visibility.error && (
        <p role="alert" className="error">
          Couldn't save: {visibility.error}
        </p>
      )}
      {rules.status === "loading" && <p className="muted">Loading…</p>}
      {rules.status === "error" && (
        <p role="alert" className="error">
          Couldn't load your choices: {rules.message}
        </p>
      )}
      {rules.status === "ready" &&
        providers.data.map((provider) => (
          <section key={provider.id}>
            <h3>{provider.label}</h3>
            {providerReady(provider) ? (
              <ProviderTree provider={provider} rules={rules.data} save={visibility.save} />
            ) : (
              <p className="muted small">
                No {provider.label} key:{" "}
                <button type="button" className="link" onClick={() => setSettings("providers")}>
                  add one in Settings → Providers
                </button>
                .
              </p>
            )}
          </section>
        ))}
    </>
  );
}

interface Family {
  label: string;
  models: ProviderModel[];
}

/** A group's families; the name is null for a provider that has no groups. */
interface Group {
  name: string | null;
  families: Family[];
}

const byLabel = (a: string, b: string) => a.localeCompare(b, undefined, { numeric: true });

/** Group, then family, then name: the order the tree lists them in. */
function groupModels(models: ProviderModel[]): Group[] {
  const groups = new Map<string | null, Map<string, ProviderModel[]>>();
  for (const model of models) {
    const families = groups.get(model.group) ?? new Map<string, ProviderModel[]>();
    families.set(model.family, [...(families.get(model.family) ?? []), model]);
    groups.set(model.group, families);
  }
  return [...groups]
    .sort(([a], [b]) => byLabel(a ?? "", b ?? ""))
    .map(([name, families]) => ({
      name,
      families: [...families]
        .sort(([a], [b]) => byLabel(a, b))
        .map(([label, members]) => ({ label, models: members.sort((a, b) => byLabel(a.name, b.name)) })),
    }));
}

function ProviderTree({
  provider,
  rules,
  save,
}: {
  provider: ProviderInfo;
  rules: VisibilityRule[];
  save: (rules: VisibilityRule[]) => void;
}) {
  const [list, reload] = useLoad<ProviderModels>(`/providers/${encodeURIComponent(provider.id)}/models`);
  const models = list.status === "ready" ? list.data.models : null;
  const groups = useMemo(() => groupModels(models ?? []), [models]);
  const shown = useMemo(
    () =>
      new Set(
        (models ?? [])
          .filter((m) => isShown(rules, { provider: provider.id, group: m.group, family: m.family, model: m.id }))
          .map((m) => m.id),
      ),
    [models, rules, provider.id],
  );
  if (list.status === "loading") return <p className="muted">Loading…</p>;
  if (list.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load the models: {list.message}
        </p>
        <button type="button" onClick={reload}>
          Retry
        </button>
      </div>
    );
  }
  if (models === null || models.length === 0) return <p className="muted small">No models.</p>;

  const count = (members: ProviderModel[]) => members.filter((m) => shown.has(m.id)).length;
  const scope = (group: string | null, family: string | null, model: string | null): Scope => ({
    provider: provider.id,
    group,
    family,
    model,
  });
  const toggle = (at: Scope) => (on: boolean) => save(setScope(rules, at, on));
  const familyNode = (group: string | null, family: Family) => (
    <Node
      key={family.label}
      label={family.label}
      shown={count(family.models)}
      total={family.models.length}
      onToggle={toggle(scope(group, family.label, null))}
    >
      {family.models.map((model) => (
        <label key={model.id} className="tree-row tree-model" title={model.id}>
          <input
            type="checkbox"
            checked={shown.has(model.id)}
            onChange={(event) => toggle(scope(group, family.label, model.id))(event.target.checked)}
          />
          <span className="tree-name">{model.name}</span>
          <span className="tree-count muted small">
            {model.prices === null
              ? "no price"
              : `${formatPrice(model.prices.prompt)} / ${formatPrice(model.prices.completion)}`}
            {provider.pricing === "estimated" && model.prices !== null && (
              <EstimateInfo pricedAs={model.priced_as} />
            )}
          </span>
        </label>
      ))}
    </Node>
  );
  return (
    <>
      <div className="tree-row">
        <Check
          state={tri(shown.size, models.length)}
          label={`All ${provider.label} models`}
          onToggle={toggle(scope(null, null, null))}
        />
        <span className="tree-name">All models</span>
        <span className="tree-count muted small">
          {shown.size} of {models.length} shown
        </span>
      </div>
      <div className="tree-children">
        {groups.map((group) =>
          group.name === null ? (
            group.families.map((family) => familyNode(null, family))
          ) : (
            <Node
              key={group.name}
              label={group.name}
              shown={count(group.families.flatMap((f) => f.models))}
              total={group.families.reduce((n, f) => n + f.models.length, 0)}
              onToggle={toggle(scope(group.name, null, null))}
            >
              {group.families.map((family) => familyNode(group.name, family))}
            </Node>
          ),
        )}
      </div>
    </>
  );
}

/**
 * A collapsible tree node with a tri-state checkbox and its count. Its children are only
 * rendered while it is open, which keeps OpenRouter's 470 models cheap.
 */
function Node({
  label,
  shown,
  total,
  onToggle,
  children,
}: {
  label: string;
  shown: number;
  total: number;
  onToggle: (on: boolean) => void;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details className="tree-node" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="tree-row">
        <Check state={tri(shown, total)} label={label} onToggle={onToggle} />
        <span className="tree-name">{label}</span>
        <span className="tree-count muted small">
          {shown} of {total} shown
        </span>
      </summary>
      {open && <div className="tree-children">{children}</div>}
    </details>
  );
}

/** A checkbox that is half-ticked while only some of what is below it is shown. */
function Check({ state, label, onToggle }: { state: Tri; label: string; onToggle: (on: boolean) => void }) {
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (box.current !== null) box.current.indeterminate = state === "some";
  }, [state]);
  return (
    <input
      ref={box}
      type="checkbox"
      aria-label={label}
      checked={state === "all"}
      onChange={() => onToggle(state !== "all")}
    />
  );
}
