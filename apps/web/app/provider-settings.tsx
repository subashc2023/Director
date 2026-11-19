import { useState } from "react";
import { api, json } from "./api";
import type { KeyInfo } from "./bindings/KeyInfo";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ServiceInfo } from "./bindings/ServiceInfo";
import { errorText, useLoad } from "./load";
import { OpenRouterPanel } from "./openrouter-panel";
import { useShell } from "./shell-state";
import { useSubmit, value } from "./form";

/**
 * The keys of a team the account manages, its personal team first: where each key in use comes
 * from, and a form to save or remove one; OpenRouter's also shows its balance, spend and
 * budgets. Then the keys of services a tool calls, such as Tavily for web search. Members of a team
 * never see its keys. What the keys paid for is under Usage.
 */
export function ProviderSettings() {
  const { teams, reloadOrgs, reloadProviders, view } = useShell();
  const managed = teams.status === "ready" ? teams.data.filter((team) => team.manages) : [];
  const [picked, setPicked] = useState<number | null>(null);
  // The open chat's team when it is one of them: the model menu sends you here for its keys.
  const chats = managed.find((team) => team.id === view?.teamId);
  const team = picked ?? chats?.id ?? managed[0]?.id ?? null;
  const [providers, reload] = useLoad<ProviderInfo[]>(team === null ? null : `/providers?team=${team}`);
  const [services, reloadServices] = useLoad<ServiceInfo[]>(
    team === null ? null : `/providers/services?team=${team}`,
  );
  // The open chat may run in this team: its model menu reads the shell's copy.
  const changed = () => {
    reload();
    reloadServices();
    reloadProviders();
  };
  if (teams.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load your teams: {teams.message}
        </p>
        <button type="button" onClick={reloadOrgs}>
          Retry
        </button>
      </div>
    );
  }
  if (providers.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load the providers: {providers.message}
        </p>
        <button type="button" onClick={reload}>
          Retry
        </button>
      </div>
    );
  }
  if (providers.status === "loading" || team === null) return <p className="muted">Loading…</p>;
  return (
    <>
      {managed.length > 1 && (
        <label className="team-select">
          Team
          <select value={team} onChange={(event) => setPicked(Number(event.target.value))}>
            {managed.map((choice) => (
              <option key={choice.id} value={choice.id}>
                {choice.label}
              </option>
            ))}
          </select>
        </label>
      )}
      {providers.data.map((provider) => (
        <section key={provider.id}>
          <h3>{provider.label}</h3>
          {provider.id === "openrouter" && <OpenRouterPanel team={team} />}
          {provider.keys.length === 0 && (
            <p className="muted small">
              No key needed · <code>{provider.base_url}</code>
            </p>
          )}
          {provider.keys.map((key) => (
            <KeyForm key={key.name} team={team} provider={provider.label} info={key} onChange={changed} />
          ))}
        </section>
      ))}
      {services.status === "error" && (
        <p role="alert" className="error">
          Couldn't load the services: {services.message}
        </p>
      )}
      {services.status === "ready" &&
        services.data.map((service) => (
          <section key={service.id}>
            <h3>{service.label}</h3>
            {service.keys.map((key) => (
              <KeyForm key={key.name} team={team} provider={service.label} info={key} onChange={changed} />
            ))}
          </section>
        ))}
    </>
  );
}

function keyStatus(info: KeyInfo): string {
  const ending = info.last4 === null ? "" : ` · ••••${info.last4}`;
  switch (info.source) {
    case "saved":
      return `Saved${ending}${info.in_environment ? ` · overrides ${info.name}` : ""}`;
    case "environment":
      return `From ${info.name}${ending}`;
    case "missing":
      return "Not set";
    case "unreadable":
      return "Can't be decrypted: the server's secret.key changed. Save it again or remove it.";
  }
}

function KeyForm({
  team,
  provider,
  info,
  onChange,
}: {
  team: number;
  provider: string;
  info: KeyInfo;
  onChange: () => void;
}) {
  const path = `/providers/keys/${encodeURIComponent(info.name)}?team=${team}`;
  const save = useSubmit(async (form) => {
    await api<KeyInfo>(path, json("PUT", { key: value(form, "key") }));
    form.reset();
    onChange();
    return null;
  });
  const [removing, setRemoving] = useState(false);
  const [removeError, setRemoveError] = useState<string | null>(null);
  async function remove() {
    const after = info.in_environment ? ` ${info.name} will be used again.` : "";
    if (!window.confirm(`Remove the ${provider} ${info.label}?${after}`)) return;
    setRemoving(true);
    setRemoveError(null);
    try {
      await api<KeyInfo>(path, { method: "DELETE" });
      onChange();
    } catch (cause) {
      setRemoveError(errorText(cause));
    } finally {
      setRemoving(false);
    }
  }
  const saved = info.source === "saved" || info.source === "unreadable";
  const error = save.error ?? removeError;
  return (
    <form className="stack key-form" onSubmit={(event) => void save.onSubmit(event)}>
      <div>
        <strong>{info.label}</strong> <span className="muted small">· {info.used_for}</span>
      </div>
      <p className={info.source === "unreadable" ? "error small" : "muted small"}>{keyStatus(info)}</p>
      <div className="row">
        <input
          name="key"
          type="password"
          aria-label={`${provider} ${info.label}`}
          placeholder={info.label}
          autoComplete="off"
          spellCheck={false}
          required
        />
        <button type="submit" disabled={save.pending}>
          Save
        </button>
        {saved && (
          <button type="button" disabled={removing} onClick={() => void remove()}>
            Remove
          </button>
        )}
        {/* Only while that save is the key in use: a Remove since then makes it untrue. */}
        {save.done && info.source === "saved" && <span role="status">Saved.</span>}
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </form>
  );
}
