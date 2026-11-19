import { useEffect, useState, type FormEvent } from "react";
import { api, ApiError, json } from "./api";
import type { DownloadTarget } from "./bindings/DownloadTarget";
import type { JoinCode } from "./bindings/JoinCode";
import type { Machine } from "./bindings/Machine";
import type { MachineList } from "./bindings/MachineList";
import type { MachineUpdate } from "./bindings/MachineUpdate";
import type { Program } from "./bindings/Program";
import type { UpdateProgram } from "./bindings/UpdateProgram";
import { downloadPath, guessTarget, joinLines, TARGET_LABELS } from "./machine-downloads";
import { LockButton, timeLeft } from "./machine-lock";
import { HARNESS_LABELS } from "./harnesses";
import { errorText } from "./load";
import { useShell } from "./shell-state";
import { formatDateTime } from "./usage";

/** How often the list reloads while the tab is open, so a machine that joins or stops shows. */
const REFRESH_MS = 5000;

/** What a machine's row says of its program, against the build this server offers for it. */
const PROGRAM_LABELS: Record<Exclude<Program, "no_build">, string> = {
  same: "Up to date",
  differs: "Out of date",
  unknown: "Can't tell its build",
};

/** Past the daemon's own wait for an update (5 minutes: the download, the check), so its 504 shows. */
const UPDATE_WAIT_MS = 330_000;
/** How long a machine has to come back on the new build once it took an update. */
const BACK_WITHIN_MS = 60_000;
/** How often the page looks for it meanwhile. */
const LOOK_EVERY_MS = 1000;

/**
 * Updates `machine` to this server's build: the machine fetches it, checks it, and restarts on it
 * (`POST /machines/:id/update`). If that would stop something running there, the user is asked
 * first. Resolves once the machine is back online on this server's build, or `false` if the user
 * said no; throws the daemon's error, or that it didn't come back within `BACK_WITHIN_MS`.
 */
async function updateProgram(machine: Machine): Promise<boolean> {
  const path = `/machines/${machine.id}/update`;
  const ask = (force: boolean) => {
    const body: UpdateProgram = { force };
    return api<void>(path, json("POST", body), UPDATE_WAIT_MS);
  };
  try {
    await ask(false);
  } catch (cause) {
    if (!(cause instanceof ApiError && cause.status === 409)) throw cause;
    if (!window.confirm(`${cause.message}. Update anyway?`)) return false;
    await ask(true);
  }
  const deadline = Date.now() + BACK_WITHIN_MS;
  while (Date.now() < deadline) {
    await new Promise((resolve) => window.setTimeout(resolve, LOOK_EVERY_MS));
    const list = await api<MachineList>("/machines");
    const now = list.machines.find((listed) => listed.id === machine.id);
    if (now?.online && now.program === "same") return true;
  }
  throw new Error(`${machine.name} didn't come back on the new build within a minute`);
}


/**
 * Settings → Machines: the computers running `director-machine` whose folders chats can work in,
 * whether each is online and offers models, whether it runs the server's own build of the
 * program (Update, or Update all, one at a time), what each shares (whole drives tagged), the MCP
 * servers it runs with their tool counts and problems, its lock with Unlock or Lock now, the teams
 * its models are shared with, and how to add one, with the server's own builds of the program
 * when it offers them. Shares, MCP servers and the lock itself are set on the machine. Removing one stops its token at once, its chats lose their
 * folders, and every chat whose model ran on it, a teammate's too, needs another.
 */
export function MachineSettings() {
  const { machines, reloadMachines } = useShell();
  // The machine being updated now, by id: one at a time, from its row or Update all.
  const [updating, setUpdating] = useState<number | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  useEffect(() => {
    reloadMachines();
    const timer = window.setInterval(reloadMachines, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [reloadMachines]);
  const outdated =
    machines.status === "ready"
      ? machines.data.machines.filter((machine) => machine.online && machine.program === "differs")
      : [];

  /** Updates each of `chosen` in turn, and stops at the first that fails or doesn't come back. */
  async function update(chosen: Machine[]) {
    setUpdateError(null);
    for (const [i, machine] of chosen.entries()) {
      setUpdating(machine.id);
      try {
        await updateProgram(machine);
      } catch (cause) {
        const left = chosen.length - i - 1;
        const why = errorText(cause);
        setUpdateError(left > 0 ? `${why}. Stopped there: ${left} not updated.` : why);
        break;
      }
    }
    setUpdating(null);
    reloadMachines();
  }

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
                  <MachineRow
                    key={machine.id}
                    machine={machine}
                    onChange={reloadMachines}
                    updating={updating}
                    onUpdate={() => void update([machine])}
                  />
                ))}
              </tbody>
            </table>
          </div>
        )}
        {updateError && (
          <p role="alert" className="error">
            {updateError}
          </p>
        )}
        {outdated.length >= 2 && (
          <button type="button" onClick={() => void update(outdated)} disabled={updating !== null}>
            Update all
          </button>
        )}
      </section>
      <section>
        <h3>Add a machine</h3>
        <JoinCommand downloads={machines.status === "ready" ? machines.data.downloads : []} />
      </section>
    </>
  );
}

function MachineRow({
  machine,
  onChange,
  updating,
  onUpdate,
}: {
  machine: Machine;
  onChange: () => void;
  /** The machine being updated now, if any: this one or another. */
  updating: number | null;
  onUpdate: () => void;
}) {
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
        {updating === machine.id ? (
          <div className="small">Updating…</div>
        ) : (
          machine.program &&
          machine.program !== "no_build" && (
            <div className="row small">
              <span className={machine.program === "same" ? "muted" : undefined}>
                {PROGRAM_LABELS[machine.program]}
              </span>
              {machine.program === "differs" && (
                <button type="button" onClick={onUpdate} disabled={updating !== null}>
                  Update
                </button>
              )}
            </div>
          )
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
        {machine.mcp.length > 0 && (
          <ul className="share-list small" aria-label={`MCP servers on ${machine.name}`}>
            {machine.mcp.map((server) => (
              <li key={server.name}>
                <span className="tag">MCP</span> {server.name} · {server.tools.length}{" "}
                {server.tools.length === 1 ? "tool" : "tools"}
                {server.problems.length > 0 && (
                  <details>
                    <summary className="muted">
                      {server.problems.length} {server.problems.length === 1 ? "problem" : "problems"}
                    </summary>
                    <ul>
                      {server.problems.map((problem, i) => (
                        <li key={i}>{problem}</li>
                      ))}
                    </ul>
                  </details>
                )}
              </li>
            ))}
          </ul>
        )}
        {machine.harnesses.length > 0 && (
          <ul className="share-list small" aria-label={`Harnesses on ${machine.name}`}>
            {machine.harnesses.map((harness) => (
              <li key={harness.kind}>
                <span className="tag">{HARNESS_LABELS[harness.kind]}</span> {harness.version}
                {harness.problems.map((problem, i) => (
                  <div key={i} className="error">
                    {problem}
                  </div>
                ))}
                {harness.warnings.length > 0 && (
                  <details>
                    <summary className="muted">
                      {harness.warnings.length} {harness.warnings.length === 1 ? "warning" : "warnings"}
                    </summary>
                    <ul>
                      {harness.warnings.map((warning, i) => (
                        <li key={i}>{warning}</li>
                      ))}
                    </ul>
                  </details>
                )}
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

/**
 * A join code, shown as the whole command to run on the other computer. Where the server offers
 * builds of `director-machine` (`downloads`), each has a link, and the command can download one
 * first: the build for this browser's OS to start with, or the one picked under For.
 */
function JoinCommand({ downloads }: { downloads: DownloadTarget[] }) {
  const [code, setCode] = useState<JoinCode | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<"copied" | "failed" | null>(null);
  // What's picked under For; until something is, the guess.
  const [choice, setChoice] = useState<DownloadTarget | "installed" | null>(null);
  const guessed = guessTarget(navigator.userAgent, downloads);
  const target = choice === "installed" ? null : choice !== null && downloads.includes(choice) ? choice : guessed;
  const links = guessed === null ? downloads : [guessed, ...downloads.filter((offered) => offered !== guessed)];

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
  const command = code === null ? null : joinLines(target, window.location.origin, code.code);
  return (
    <div className="stack">
      {downloads.length === 0 ? (
        <p className="muted small">
          Get <code>director-machine</code> from whoever runs this server. On the computer, run the join command,
          then <code>director-machine run</code>. Run it alone to list its other commands.
        </p>
      ) : (
        <>
          <p className="muted small">
            On the computer, run the join command, then the program with <code>run</code>. Run alone, it lists its
            other commands.
          </p>
          <div className="row small">
            <span>Download</span>
            {links.map((offered) => (
              <a key={offered} href={downloadPath(offered)} download>
                {TARGET_LABELS[offered]}
              </a>
            ))}
          </div>
        </>
      )}
      {command !== null && code !== null && (
        <>
          {downloads.length > 0 && (
            <label className="row small">
              For
              <select
                value={target ?? "installed"}
                onChange={(event) => {
                  const picked = event.target.value;
                  setChoice(downloads.find((offered) => offered === picked) ?? "installed");
                  setCopied(null);
                }}
              >
                {links.map((offered) => (
                  <option key={offered} value={offered}>
                    {TARGET_LABELS[offered]}
                  </option>
                ))}
                <option value="installed">Already installed</option>
              </select>
            </label>
          )}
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
