import { useEffect, useState, type FormEvent } from "react";
import { api, json } from "./api";
import type { JoinCode } from "./bindings/JoinCode";
import type { Machine } from "./bindings/Machine";
import type { MachineUpdate } from "./bindings/MachineUpdate";
import { LockButton, timeLeft } from "./machine-lock";
import { errorText } from "./load";
import { useShell } from "./shell-state";
import { formatDateTime } from "./usage";

/** How often the list reloads while the tab is open, so a machine that joins or stops shows. */
const REFRESH_MS = 5000;

/**
 * Settings → Machines: the computers running `director-machine` whose folders chats can work in,
 * whether each is online and offers models, what each shares (whole drives tagged), its lock with
 * Unlock or Lock now, the teams its models are shared with, and how to add one. Shares and the
 * lock itself are set on the machine. Removing one stops its token at once, its chats lose their
 * folders, and every chat whose model ran on it, a teammate's too, needs another.
 */
export function MachineSettings() {
  const { machines, reloadMachines } = useShell();
  useEffect(() => {
    reloadMachines();
    const timer = window.setInterval(reloadMachines, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [reloadMachines]);
  return (
    <>
      <section>
        <h3>Machines</h3>
        {machines.status === "loading" && <p className="muted">Loading…</p>}
        {machines.status === "error" && (
          <div>
            <p role="alert" className="error">
              Couldn't load your machines: {machines.message}
            </p>
            <button type="button" onClick={reloadMachines}>
              Retry
            </button>
          </div>
        )}
        {machines.status === "ready" && machines.data.machines.length === 0 && (
          <p className="muted">No machines yet.</p>
        )}
        {machines.status === "ready" && machines.data.machines.length > 0 && (
          <div className="table-scroll">
            <table>
              <thead>
                <tr>
                  <th>Machine</th>
                  <th>Status</th>
                  <th>
                    <span className="visually-hidden">Remove</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {machines.data.machines.map((machine) => (
                  <MachineRow key={machine.id} machine={machine} onChange={reloadMachines} />
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
      <section>
        <h3>Add a machine</h3>
        <JoinCommand />
      </section>
    </>
  );
}

function MachineRow({ machine, onChange }: { machine: Machine; onChange: () => void }) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const path = `/machines/${machine.id}`;

  async function rename(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const field = event.currentTarget.elements.namedItem("name");
    const name = field instanceof HTMLInputElement ? field.value : "";
    if (name.trim() === machine.name) return;
    setPending(true);
    setError(null);
    try {
      const update: MachineUpdate = { name };
      await api<Machine>(path, json("PATCH", update));
      onChange();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }

  async function remove() {
    const warning = `Remove ${machine.name}? It disconnects now. Your chats lose its folders, and every chat on its models, teammates' too, needs another.`;
    if (!window.confirm(warning)) return;
    setPending(true);
    setError(null);
    try {
      await api<void>(path, { method: "DELETE" });
      onChange();
    } catch (cause) {
      setError(errorText(cause));
      setPending(false);
    }
  }

  return (
    <tr>
      <td>
        <form className="row" onSubmit={(event) => void rename(event)}>
          <input name="name" aria-label={`Name of ${machine.name}`} defaultValue={machine.name} maxLength={100} required />
          <button type="submit" disabled={pending}>
            Rename
          </button>
        </form>
        <div className="muted small">
          {machine.os} · added {formatDateTime(machine.created_at)}
        </div>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        <ModelTeams machine={machine} onChange={onChange} />
      </td>
      <td>
        {machine.online ? (
          machine.offers_models ? (
            "Online · offers models"
          ) : (
            "Online"
          )
        ) : (
          <span className="muted">Offline · last seen {formatDateTime(machine.last_seen_at)}</span>
        )}
        {machine.online && machine.lock.state !== "off" && (
          <div className="row">
            <span>
              {machine.lock.state === "locked" ? "Locked" : `Unlocked · ${timeLeft(machine.lock.for_secs)}`}
            </span>
            <LockButton machine={machine} onChange={onChange} />
          </div>
        )}
        {machine.shares.length > 0 && (
          <ul className="share-list small" aria-label={`Shared on ${machine.name}`}>
            {machine.shares.map((share) => (
              <li key={share.path}>
                {share.path}
                {share.whole_drive && <span className="tag">whole drive</span>}
              </li>
            ))}
          </ul>
        )}
      </td>
      <td>
        <button type="button" onClick={() => void remove()} disabled={pending}>
          Remove
        </button>
      </td>
    </tr>
  );
}

/**
 * Which teams' chats may run their models on `machine`: a box for each team of an org the account
 * may use. Shown while the machine offers models, or is shared with one of those teams already.
 */
function ModelTeams({ machine, onChange }: { machine: Machine; onChange: () => void }) {
  const { teams } = useShell();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const choices = teams.status === "ready" ? teams.data.filter((team) => !team.personal) : [];
  const shared = choices.some((team) => machine.model_teams.includes(team.id));
  if (choices.length === 0 || !(machine.offers_models || shared)) return null;

  async function toggle(team: number, share: boolean) {
    setPending(true);
    setError(null);
    try {
      await api<void>(`/machines/${machine.id}/model-teams/${team}`, { method: share ? "PUT" : "DELETE" });
      onChange();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }

  return (
    <fieldset className="team-picks small">
      <legend>Share models with</legend>
      {choices.map((team) => (
        <label key={team.id}>
          <input
            type="checkbox"
            checked={machine.model_teams.includes(team.id)}
            disabled={pending}
            onChange={(event) => void toggle(team.id, event.target.checked)}
          />{" "}
          {team.label}
        </label>
      ))}
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </fieldset>
  );
}

/** A join code, shown as the whole command to run on the other computer. */
function JoinCommand() {
  const [code, setCode] = useState<JoinCode | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<"copied" | "failed" | null>(null);

  async function make() {
    setPending(true);
    setError(null);
    setCopied(null);
    try {
      setCode(await api<JoinCode>("/machines/join-codes", { method: "POST" }));
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }

  // The server's address as this page reaches it; the machine refuses plain http to another computer.
  const command = code === null ? null : `director-machine join ${window.location.origin} ${code.code}`;
  return (
    <div className="stack">
      <p className="muted small">
        Install <code>director-machine</code> on the computer (see the README), run the join command there, then{" "}
        <code>director-machine run</code>. Run it alone to list its other commands.
      </p>
      {command !== null && code !== null && (
        <>
          <code className="join-command">{command}</code>
          <div className="row">
            <button
              type="button"
              onClick={() =>
                void navigator.clipboard.writeText(command).then(
                  () => setCopied("copied"),
                  () => setCopied("failed"),
                )
              }
            >
              Copy
            </button>
            {copied === "copied" && <span role="status">Copied.</span>}
            {copied === "failed" && <span role="status">Couldn't copy; select it instead.</span>}
            <span className="muted small">Single use · expires {formatDateTime(code.expires_at)}</span>
          </div>
        </>
      )}
      <div className="row">
        <button type="button" onClick={() => void make()} disabled={pending}>
          {code === null ? "Get join command" : "Get another"}
        </button>
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </div>
  );
}
