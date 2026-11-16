import { useState, type FormEvent } from "react";
import { api, json } from "./api";
import type { CreatedInvite } from "./bindings/CreatedInvite";
import type { Invite } from "./bindings/Invite";
import type { MemberUpdate } from "./bindings/MemberUpdate";
import type { NewInvite } from "./bindings/NewInvite";
import type { Org } from "./bindings/Org";
import type { OrgName } from "./bindings/OrgName";
import type { OrgTeam } from "./bindings/OrgTeam";
import type { Role } from "./bindings/Role";
import type { TeamMachine } from "./bindings/TeamMachine";
import type { TeamName } from "./bindings/TeamName";
import type { User } from "./bindings/User";
import { errorText } from "./load";
import { useLoad, useShell } from "./shell-state";
import { formatDateTime } from "./usage";

const ROLE_LABEL: Record<Role, string> = { owner: "Owner", admin: "Admin", member: "Member" };

/** Mirrors the daemon's limit on org and team names. */
const NAME_MAX = 100;

/**
 * Settings → Organizations: the orgs the account is in besides its personal one, with their
 * members, teams and invites, and a form to make one. What each person may change follows their
 * role; the daemon checks every change again.
 */
export function OrgSettings({ user }: { user: User }) {
  const { orgs, reloadOrgs } = useShell();
  if (orgs.status === "loading") return <p className="muted">Loading…</p>;
  if (orgs.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load your organizations: {orgs.message}
        </p>
        <button type="button" onClick={reloadOrgs}>
          Retry
        </button>
      </div>
    );
  }
  const shared = orgs.data.filter((org) => !org.personal);
  return (
    <>
      <p className="muted small">Teams share provider keys without revealing them. Chats stay private.</p>
      {shared.map((org) => (
        <OrgSection key={org.id} org={org} me={user.id} onChange={reloadOrgs} />
      ))}
      <section>
        <h3>New organization</h3>
        <NameForm
          label="Name"
          submit="Create"
          onSave={async (name) => {
            const input: OrgName = { name };
            await api<Org>("/orgs", json("POST", input));
            reloadOrgs();
          }}
          resetOnSave
        />
      </section>
    </>
  );
}

/** A call's pending flag and last error, for the buttons that make one. */
function useAction(onDone: () => void) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run(call: () => Promise<unknown>) {
    setPending(true);
    setError(null);
    try {
      await call();
      onDone();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }
  return { pending, error, run };
}

function Problem({ error }: { error: string | null }) {
  return error === null ? null : (
    <p role="alert" className="error">
      {error}
    </p>
  );
}

/** One name field and its button: making an org or team, or renaming one. */
function NameForm({
  label,
  submit,
  initial = "",
  onSave,
  resetOnSave = false,
}: {
  label: string;
  submit: string;
  initial?: string;
  onSave: (name: string) => Promise<void>;
  resetOnSave?: boolean;
}) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const field = form.elements.namedItem("name");
    const name = field instanceof HTMLInputElement ? field.value : "";
    if (name.trim() === initial) return;
    setPending(true);
    setError(null);
    try {
      await onSave(name);
      if (resetOnSave) form.reset();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }
  return (
    <form className="stack" onSubmit={(event) => void save(event)}>
      <div className="row">
        <input name="name" aria-label={label} placeholder={label} defaultValue={initial} maxLength={NAME_MAX} required />
        <button type="submit" disabled={pending}>
          {submit}
        </button>
      </div>
      <Problem error={error} />
    </form>
  );
}

function OrgSection({ org, me, onChange }: { org: Org; me: number; onChange: () => void }) {
  const manages = org.role !== "member";
  const owns = org.role === "owner";
  const action = useAction(onChange);
  const base = `/orgs/${org.id}`;

  function leave() {
    if (!window.confirm(`Leave ${org.name}? Your chats in its teams won't run until you move them.`)) return;
    void action.run(() => api<void>(`${base}/members/${me}`, { method: "DELETE" }));
  }

  function remove() {
    const warning =
      `Delete ${org.name}? Its keys and invites are deleted, and its chats move to their owners' ` +
      "personal teams. This can't be undone.";
    if (!window.confirm(warning)) return;
    void action.run(() => api<void>(base, { method: "DELETE" }));
  }

  return (
    <section className="org">
      <h3>
        {org.name}
        <span className="tag">{ROLE_LABEL[org.role]}</span>
      </h3>
      {manages && (
        <NameForm
          label="Organization name"
          submit="Rename"
          initial={org.name}
          onSave={async (name) => {
            const input: OrgName = { name };
            await api<void>(base, json("PATCH", input));
            onChange();
          }}
        />
      )}
      <h4>Members</h4>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Name</th>
              <th>Role</th>
              <th>
                <span className="visually-hidden">Remove</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {org.members.map((member) => (
              <MemberRow
                key={member.user_id}
                org={org}
                member={member}
                me={me}
                onChange={onChange}
              />
            ))}
          </tbody>
        </table>
      </div>
      <h4>Teams</h4>
      {org.teams.map((team) => (
        <TeamRow key={team.id} org={org} team={team} me={me} onChange={onChange} />
      ))}
      {manages && (
        <NameForm
          label="New team"
          submit="Add team"
          onSave={async (name) => {
            const input: TeamName = { name };
            await api<void>(`${base}/teams`, json("POST", input));
            onChange();
          }}
          resetOnSave
        />
      )}
      {manages && <Invites org={org} />}
      <div className="row org-leave">
        <button type="button" onClick={leave} disabled={action.pending}>
          Leave {org.name}
        </button>
        {owns && (
          <button type="button" onClick={remove} disabled={action.pending}>
            Delete {org.name}
          </button>
        )}
      </div>
      <Problem error={action.error} />
    </section>
  );
}

function MemberRow({
  org,
  member,
  me,
  onChange,
}: {
  org: Org;
  member: Org["members"][number];
  me: number;
  onChange: () => void;
}) {
  const action = useAction(onChange);
  const path = `/orgs/${org.id}/members/${member.user_id}`;
  const owns = org.role === "owner";
  // Admins manage admins and members; only owners touch owners or make one.
  const canChange = org.role !== "member" && (owns || member.role !== "owner");
  const roles: Role[] = owns ? ["owner", "admin", "member"] : ["admin", "member"];
  const self = member.user_id === me;

  function setRole(role: Role) {
    const input: MemberUpdate = { role };
    void action.run(() => api<void>(path, json("PATCH", input)));
  }

  function remove() {
    if (!window.confirm(`Remove ${member.name} from ${org.name}? Their chats in its teams won't run until moved.`)) {
      return;
    }
    void action.run(() => api<void>(path, { method: "DELETE" }));
  }

  return (
    <tr>
      <td>
        {member.name}
        {self && <span className="tag">you</span>}
        <div className="muted small">{member.email}</div>
        <Problem error={action.error} />
      </td>
      <td>
        {canChange ? (
          <select
            aria-label={`Role of ${member.name}`}
            value={member.role}
            disabled={action.pending}
            onChange={(event) => setRole(event.target.value as Role)}
          >
            {roles.map((role) => (
              <option key={role} value={role}>
                {ROLE_LABEL[role]}
              </option>
            ))}
          </select>
        ) : (
          ROLE_LABEL[member.role]
        )}
      </td>
      <td>
        {canChange && !self && (
          <button type="button" onClick={remove} disabled={action.pending}>
            Remove
          </button>
        )}
      </td>
    </tr>
  );
}

function TeamRow({ org, team, me, onChange }: { org: Org; team: OrgTeam; me: number; onChange: () => void }) {
  const action = useAction(onChange);
  const manages = org.role !== "member";
  const path = `/teams/${team.id}`;
  const nameOf = (id: number) => org.members.find((member) => member.user_id === id)?.name ?? `Account ${id}`;
  const outside = org.members.filter((member) => !team.members.includes(member.user_id));
  const inIt = team.members.includes(me);

  function remove() {
    const warning = `Delete ${team.name}? Its keys are deleted, and its chats move to their owners' personal teams.`;
    if (!window.confirm(warning)) return;
    void action.run(() => api<void>(path, { method: "DELETE" }));
  }

  return (
    <div className="team">
      <div className="row">
        <strong>{team.name}</strong>
        {manages && (
          <button type="button" aria-label={`Delete ${team.name}`} onClick={remove} disabled={action.pending}>
            Delete
          </button>
        )}
        {!manages && inIt && (
          <button
            type="button"
            aria-label={`Leave ${team.name}`}
            disabled={action.pending}
            onClick={() => void action.run(() => api<void>(`${path}/members/${me}`, { method: "DELETE" }))}
          >
            Leave
          </button>
        )}
      </div>
      {(manages || inIt) && <TeamMachines team={team} manages={manages} />}
      <ul className="team-members">
        {team.members.length === 0 && <li className="muted small">No members</li>}
        {team.members.map((id) => (
          <li key={id}>
            {nameOf(id)}
            {manages && (
              <button
                type="button"
                className="icon-btn"
                aria-label={`Remove ${nameOf(id)} from ${team.name}`}
                title="Remove from team"
                disabled={action.pending}
                onClick={() => void action.run(() => api<void>(`${path}/members/${id}`, { method: "DELETE" }))}
              >
                ×
              </button>
            )}
          </li>
        ))}
      </ul>
      {manages && (
        <div className="row">
          {outside.length > 0 && (
            <select
              aria-label={`Add a member to ${team.name}`}
              value=""
              disabled={action.pending}
              onChange={(event) =>
                void action.run(() => api<void>(`${path}/members/${event.target.value}`, { method: "PUT" }))
              }
            >
              <option value="" disabled>
                Add a member…
              </option>
              {outside.map((member) => (
                <option key={member.user_id} value={member.user_id}>
                  {member.name}
                </option>
              ))}
            </select>
          )}
          <NameForm
            label={`Name of ${team.name}`}
            submit="Rename"
            initial={team.name}
            onSave={async (name) => {
              const input: TeamName = { name };
              await api<void>(path, json("PATCH", input));
              onChange();
            }}
          />
        </div>
      )}
      <Problem error={action.error} />
    </div>
  );
}

/**
 * The machines whose models `team`'s chats may run on because their owners share them, each with
 * whose it is, and Stop sharing for its owner and the team's managers. Nothing while there are none.
 */
function TeamMachines({ team, manages }: { team: OrgTeam; manages: boolean }) {
  const [machines, reload] = useLoad<TeamMachine[]>(`/teams/${team.id}/machines`);
  const action = useAction(reload);
  if (machines.status === "error") return <Problem error={`Couldn't load its machines: ${machines.message}`} />;
  if (machines.status !== "ready" || machines.data.length === 0) return null;
  return (
    <>
      <ul className="team-members" aria-label={`Machines shared with ${team.name}`}>
        {machines.data.map((machine) => (
          <li key={machine.id}>
            Models on {machine.name} · {machine.owner}{" "}
            {(manages || machine.mine) && (
              <button
                type="button"
                aria-label={`Stop sharing ${machine.name}'s models with ${team.name}`}
                disabled={action.pending}
                onClick={() =>
                  void action.run(() =>
                    api<void>(`/machines/${machine.id}/model-teams/${team.id}`, { method: "DELETE" }),
                  )
                }
              >
                Stop sharing
              </button>
            )}
          </li>
        ))}
      </ul>
      <Problem error={action.error} />
    </>
  );
}

/** The org's invite links: a form to make one, and the unused ones, which can be revoked. */
function Invites({ org }: { org: Org }) {
  const base = `/orgs/${org.id}/invites`;
  const [invites, reload] = useLoad<Invite[]>(base);
  const [created, setCreated] = useState<CreatedInvite | null>(null);
  const [copied, setCopied] = useState<"copied" | "failed" | null>(null);
  const action = useAction(reload);
  const teamName = (id: number) => org.teams.find((team) => team.id === id)?.name ?? `Team ${id}`;

  function make(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const input: NewInvite = {
      role: form.get("role") === "admin" ? "admin" : "member",
      team_ids: form.getAll("team").map(Number),
    };
    setCopied(null);
    void action.run(async () => setCreated(await api<CreatedInvite>(base, json("POST", input))));
  }

  // The token stays in the fragment, which browsers never send to the server.
  const link = created === null ? null : `${window.location.origin}/invite#${created.token}`;
  return (
    <>
      <h4>Invites</h4>
      <form className="stack invite-form" onSubmit={make}>
        <label>
          Role{" "}
          <select name="role" defaultValue="member">
            <option value="member">Member</option>
            <option value="admin">Admin</option>
          </select>
        </label>
        <fieldset className="team-picks">
          <legend>Teams</legend>
          {org.teams.map((team) => (
            <label key={team.id}>
              <input type="checkbox" name="team" value={team.id} defaultChecked={team.name === "Everyone"} /> {team.name}
            </label>
          ))}
        </fieldset>
        <div className="row">
          <button type="submit" disabled={action.pending}>
            Create invite link
          </button>
        </div>
      </form>
      {link !== null && created !== null && (
        <div className="stack">
          <code className="join-command">{link}</code>
          <div className="row">
            <button
              type="button"
              onClick={() =>
                void navigator.clipboard.writeText(link).then(
                  () => setCopied("copied"),
                  () => setCopied("failed"),
                )
              }
            >
              Copy
            </button>
            {copied === "copied" && <span role="status">Copied.</span>}
            {copied === "failed" && <span role="status">Couldn't copy; select it instead.</span>}
          </div>
          <p className="muted small">
            Anyone with this link can join. Single use · expires {formatDateTime(created.invite.expires_at)} · shown
            once.
          </p>
        </div>
      )}
      <Problem error={action.error} />
      {invites.status === "error" && (
        <p role="alert" className="error">
          Couldn't load the invites: {invites.message}
        </p>
      )}
      {invites.status === "ready" && invites.data.length > 0 && (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Pending invite</th>
                <th>Expires</th>
                <th>
                  <span className="visually-hidden">Revoke</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {invites.data.map((invite) => (
                <tr key={invite.id}>
                  <td>
                    {ROLE_LABEL[invite.role]}
                    {invite.team_ids.length > 0 && ` in ${invite.team_ids.map(teamName).join(", ")}`}
                    <div className="muted small">
                      By {invite.invited_by} · {formatDateTime(invite.created_at)}
                    </div>
                  </td>
                  <td>{formatDateTime(invite.expires_at)}</td>
                  <td>
                    <button
                      type="button"
                      disabled={action.pending}
                      onClick={() => void action.run(() => api<void>(`${base}/${invite.id}`, { method: "DELETE" }))}
                    >
                      Revoke
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </>
  );
}
