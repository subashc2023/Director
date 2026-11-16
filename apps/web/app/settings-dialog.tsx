import { Building2, KeyRound, ListChecks, Monitor, Palette as PaletteIcon, UserRound, Users, X } from "lucide-react";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { Link, useNavigate, useRevalidator } from "react-router";
import { AccountsSettings } from "./accounts-settings";
import { api, json } from "./api";
import { PASSWORD } from "./auth";
import type { AddingPasskey } from "./bindings/AddingPasskey";
import type { AddPasskey } from "./bindings/AddPasskey";
import type { ChangePassword } from "./bindings/ChangePassword";
import type { DeleteAccount } from "./bindings/DeleteAccount";
import type { FinishPasskey } from "./bindings/FinishPasskey";
import type { KeyInfo } from "./bindings/KeyInfo";
import type { Login } from "./bindings/Login";
import type { PasskeyInfo } from "./bindings/PasskeyInfo";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { RemovePasskey } from "./bindings/RemovePasskey";
import type { TeamSpend } from "./bindings/TeamSpend";
import type { UpdateProfile } from "./bindings/UpdateProfile";
import type { User } from "./bindings/User";
import { errorText } from "./load";
import { MachineSettings } from "./machine-settings";
import { ModelSettings } from "./model-settings";
import { OrgSettings } from "./org-settings";
import { createPasskey } from "./passkey";
import { CHAT_WIDTH, setPrefs, shownMode, usePrefs, type Theme, type ToolStyle, type UserStyle } from "./prefs";
import { ACCENTS, PALETTES, type Palette, type ThemeMode } from "./themes";
import { formatDateTime, SpendCells } from "./usage";
import { useLoad, useShell } from "./shell-state";

export type SettingsTab =
  | "account"
  | "organizations"
  | "providers"
  | "models"
  | "machines"
  | "appearance"
  | "accounts";

const TABS: { id: SettingsTab; label: string; icon: typeof UserRound }[] = [
  { id: "account", label: "Account", icon: UserRound },
  { id: "organizations", label: "Organizations", icon: Building2 },
  { id: "providers", label: "Providers", icon: KeyRound },
  { id: "models", label: "Models", icon: ListChecks },
  { id: "machines", label: "Machines", icon: Monitor },
  { id: "appearance", label: "Appearance", icon: PaletteIcon },
  // The server owner's alone (`serverOwner`).
  { id: "accounts", label: "Accounts", icon: Users },
];

/**
 * Settings, as a modal over whatever page is open: a native <dialog> shown with showModal(), so
 * focus stays inside, Esc closes it and the page behind is inert. Open while `tab` isn't null.
 * `serverOwner`: the account owns this server (`AuthState::server_owner`), so it sees Accounts.
 * `passkeys`: the domain passkeys work at, if the server offers them (`AuthState::passkeys`).
 */
export function SettingsDialog({
  user,
  serverOwner,
  passkeys,
  tab,
  onTab,
  onClose,
}: {
  user: User;
  serverOwner: boolean;
  passkeys: string | null;
  tab: SettingsTab | null;
  onTab: (tab: SettingsTab) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  // Where the last press began: a press that starts on the backdrop and ends there closes the
  // dialog, but a text selection dragged out of a field doesn't.
  const pressedBackdrop = useRef(false);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (tab !== null && !element.open) element.showModal();
    if (tab === null && element.open) element.close();
  }, [tab]);

  return (
    <dialog
      ref={dialog}
      className="settings"
      aria-labelledby="settings-title"
      onClose={onClose}
      onPointerDown={(event) => {
        pressedBackdrop.current = event.target === event.currentTarget;
      }}
      onClick={(event) => {
        if (pressedBackdrop.current && event.target === event.currentTarget) event.currentTarget.close();
      }}
    >
      {tab !== null && (
        <div className="settings-frame">
          <header className="settings-head">
            <h2 id="settings-title">Settings</h2>
            <button type="button" className="icon-btn" aria-label="Close" onClick={() => dialog.current?.close()}>
              <X size={18} aria-hidden="true" />
            </button>
          </header>
          <nav className="settings-nav" aria-label="Settings sections">
            {TABS.filter((item) => item.id !== "accounts" || serverOwner).map((item) => {
              const Icon = item.icon;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-current={item.id === tab ? "page" : undefined}
                  onClick={() => onTab(item.id)}
                >
                  <Icon size={16} aria-hidden="true" />
                  {item.label}
                </button>
              );
            })}
          </nav>
          {/* Keyed, so each tab opens scrolled to its top. */}
          <div className="settings-panel" key={tab}>
            {tab === "account" && <AccountSettings user={user} serverOwner={serverOwner} passkeys={passkeys} />}
            {tab === "organizations" && <OrgSettings user={user} />}
            {tab === "providers" && <ProviderSettings />}
            {tab === "models" && <ModelSettings />}
            {tab === "machines" && <MachineSettings />}
            {tab === "appearance" && <AppearanceSettings />}
            {tab === "accounts" && serverOwner && <AccountsSettings user={user} />}
          </div>
        </div>
      )}
    </dialog>
  );
}

/** A form's pending flag, its last error, and whether its last submit worked. */
function useSubmit(run: (form: HTMLFormElement) => Promise<string | null>) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  async function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    setPending(true);
    setError(null);
    setDone(false);
    try {
      const refused = await run(form);
      setError(refused);
      setDone(refused === null);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }
  return { pending, error, done, onSubmit };
}

function value(form: HTMLFormElement, name: string): string {
  const field = form.elements.namedItem(name);
  return field instanceof HTMLInputElement ? field.value : "";
}

/**
 * The keys of a team the account manages, its personal team first: what they paid for, where
 * each key in use comes from, and a form to save or remove one; OpenRouter's links to its own
 * account and catalog pages. Members of a team never see its keys.
 */
function ProviderSettings() {
  const { teams, reloadOrgs, reloadProviders, view, setSettings } = useShell();
  const managed = teams.status === "ready" ? teams.data.filter((team) => team.manages) : [];
  const [picked, setPicked] = useState<number | null>(null);
  // The open chat's team when it is one of them: the model menu sends you here for its keys.
  const chats = managed.find((team) => team.id === view?.teamId);
  const team = picked ?? chats?.id ?? managed[0]?.id ?? null;
  const [providers, reload] = useLoad<ProviderInfo[]>(team === null ? null : `/providers?team=${team}`);
  // The open chat may run in this team: its model menu reads the shell's copy.
  const changed = () => {
    reload();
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
          Keys of
          <select value={team} onChange={(event) => setPicked(Number(event.target.value))}>
            {managed.map((choice) => (
              <option key={choice.id} value={choice.id}>
                {choice.label}
              </option>
            ))}
          </select>
        </label>
      )}
      <TeamSpent team={team} />
      {providers.data.map((provider) => (
        <section key={provider.id}>
          <h3>{provider.label}</h3>
          {provider.id === "openrouter" && (
            <p className="small">
              <Link to={`/providers/openrouter?team=${team}`} onClick={() => setSettings(null)}>
                Account and models
              </Link>
            </p>
          )}
          {provider.keys.length === 0 && (
            <p className="muted small">No key needed. Calls go to {provider.base_url}.</p>
          )}
          {provider.keys.map((key) => (
            <KeyForm key={key.name} team={team} provider={provider.label} info={key} onChange={changed} />
          ))}
        </section>
      ))}
    </>
  );
}

/** What `team`'s keys paid for in chats (`GET /api/teams/:id/spend`). */
function TeamSpent({ team }: { team: number }) {
  const [spent, reload] = useLoad<TeamSpend>(`/teams/${team}/spend`);
  return (
    <section>
      <h3>Spent in chats</h3>
      {spent.status === "loading" && <p className="muted">Loading…</p>}
      {spent.status === "error" && (
        <div className="row">
          <p role="alert" className="error">
            {spent.message}
          </p>
          <button type="button" onClick={reload}>
            Retry
          </button>
        </div>
      )}
      {spent.status === "ready" && (
        <>
          <p className="muted small">
            The model calls this team's keys paid for, as each call reported or was priced. A chat moved to another
            team leaves what it spent here.
          </p>
          <div className="table-scroll">
            <table>
              <thead>
                <tr>
                  <th>Spend</th>
                  <th className="num">Today</th>
                  <th className="num">This week</th>
                  <th className="num">This month</th>
                  <th className="num">All time</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <th scope="row">
                    {spent.data.model_calls.toLocaleString()} model {spent.data.model_calls === 1 ? "call" : "calls"}
                  </th>
                  <SpendCells spend={spent.data.spend} />
                </tr>
              </tbody>
            </table>
          </div>
          {spent.data.unpriced_calls > 0 && (
            <p className="muted small">
              {spent.data.unpriced_calls.toLocaleString()} of them came without a price and aren't counted.
            </p>
          )}
        </>
      )}
    </section>
  );
}

function keyStatus(info: KeyInfo): string {
  const ending = info.last4 === null ? "" : `, ending ${info.last4}`;
  switch (info.source) {
    case "saved":
      return `Saved here${ending}${info.in_environment ? `. Overrides ${info.name}.` : "."}`;
    case "environment":
      return `From ${info.name}${ending}.`;
    case "missing":
      return "Not set.";
    case "unreadable":
      return "Saved here, but it can't be decrypted: the data folder's secret.key changed. Save it again or remove it.";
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
    const after = info.in_environment ? `Calls will use ${info.name} again.` : "Nothing will be set.";
    if (!window.confirm(`Remove the saved ${provider} ${info.label.toLowerCase()}? ${after}`)) return;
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
          placeholder={`Paste ${saved || info.source === "environment" ? "a new" : "the"} ${info.label}`}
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

function AccountSettings({
  user,
  serverOwner,
  passkeys,
}: {
  user: User;
  serverOwner: boolean;
  passkeys: string | null;
}) {
  return (
    <>
      <section>
        <h3>Profile</h3>
        <ProfileForm user={user} />
      </section>
      <section>
        <h3>Password</h3>
        <PasswordForm />
      </section>
      <section>
        <h3>Passkeys</h3>
        <Passkeys domain={passkeys} />
      </section>
      <section>
        <h3>Sign-ins</h3>
        <Logins />
      </section>
      <section>
        <h3>Your data</h3>
        <p className="muted small">Your account, organizations and chats, as one file.</p>
        <a href="/api/me/export" download>
          Export my data
        </a>
      </section>
      {/* The server's owner can't: their org marks which teams use the server's own keys. */}
      {!serverOwner && (
        <section>
          <h3>Delete account</h3>
          <DeleteAccountForm />
        </section>
      )}
    </>
  );
}

/** Deletes the account for good, given its password, then leaves for the sign-in page. */
function DeleteAccountForm() {
  const { pending, error, onSubmit } = useSubmit(async (form) => {
    const input: DeleteAccount = { password: value(form, "password") };
    await api<void>("/me", json("DELETE", input));
    window.location.assign("/signin");
    return null;
  });
  return (
    <form className="stack" onSubmit={(event) => void onSubmit(event)}>
      <p className="muted small">
        Your chats, machines and keys, and the organizations only you are in, are deleted. It can't be undone.
      </p>
      <label>
        Password
        <input name="password" type="password" autoComplete="current-password" required />
      </label>
      <div className="row">
        <button type="submit" className="danger" disabled={pending}>
          Delete account
        </button>
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </form>
  );
}

function ProfileForm({ user }: { user: User }) {
  const { revalidate } = useRevalidator();
  const { pending, error, done, onSubmit } = useSubmit(async (form) => {
    const input: UpdateProfile = { name: value(form, "name") };
    await api<User>("/me", json("PATCH", input));
    // The shell's loader holds the name the user menu shows.
    await revalidate();
    return null;
  });
  return (
    <form className="stack" onSubmit={(event) => void onSubmit(event)}>
      <label>
        Name
        <input name="name" defaultValue={user.name} autoComplete="name" required />
      </label>
      <label>
        Email
        <input value={user.email} readOnly />
      </label>
      <div className="row">
        <button type="submit" disabled={pending}>
          Save
        </button>
        {done && <span role="status">Saved.</span>}
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </form>
  );
}

function PasswordForm() {
  const { pending, error, done, onSubmit } = useSubmit(async (form) => {
    const next = value(form, "new_password");
    if (next !== value(form, "confirm")) return "The two new passwords differ.";
    const input: ChangePassword = { current_password: value(form, "current_password"), new_password: next };
    await api<void>("/me/password", json("POST", input));
    form.reset();
    return null;
  });
  return (
    <form className="stack" onSubmit={(event) => void onSubmit(event)}>
      <label>
        Current password
        <input name="current_password" type="password" autoComplete="current-password" required />
      </label>
      <label>
        New password
        <input
          name="new_password"
          type="password"
          autoComplete="new-password"
          required
          minLength={PASSWORD.min}
          maxLength={PASSWORD.max}
        />
      </label>
      <label>
        Confirm new password
        <input
          name="confirm"
          type="password"
          autoComplete="new-password"
          required
          minLength={PASSWORD.min}
          maxLength={PASSWORD.max}
        />
      </label>
      <div className="row">
        <button type="submit" disabled={pending}>
          Change password
        </button>
        {done && <span role="status">Changed. Other browsers are signed out.</span>}
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </form>
  );
}

/**
 * The account's passkeys, and adding or removing one, each with the password. With any, signing
 * in takes the password and then a passkey; the first one added signs out the other devices.
 * Passkeys work only on a page at `domain`, the server's own; `null`: the server can't offer them.
 */
function Passkeys({ domain }: { domain: string | null }) {
  const [passkeys, reload] = useLoad<PasskeyInfo[]>("/me/passkeys");
  const [added, setAdded] = useState<"first" | "more" | null>(null);
  const { pending, error, onSubmit } = useSubmit(async (form) => {
    const first = passkeys.status === "ready" && passkeys.data.length === 0;
    const start: AddPasskey = { password: value(form, "password") };
    const adding = await api<AddingPasskey>("/me/passkeys", json("POST", start));
    const credential = await createPasskey(adding.options);
    const finish: FinishPasskey = { registration: adding.registration, name: value(form, "name"), credential };
    await api<PasskeyInfo>("/me/passkeys/finish", json("POST", finish));
    form.reset();
    setAdded(first ? "first" : "more");
    reload();
    return null;
  });
  if (domain === null) {
    return <p className="muted small">This server can't offer passkeys: its address needs a domain name.</p>;
  }
  if (window.location.hostname !== domain) {
    return (
      <p className="muted small">
        Passkeys work only at <code>{domain}</code>. Open this page there to add one.
      </p>
    );
  }
  return (
    <div className="stack">
      <p className="muted small">With a passkey, signing in takes your password and then the passkey.</p>
      {passkeys.status === "loading" && <p className="muted">Loading…</p>}
      {passkeys.status === "error" && (
        <div>
          <p role="alert" className="error">
            Couldn't load passkeys: {passkeys.message}
          </p>
          <button type="button" onClick={reload}>
            Retry
          </button>
        </div>
      )}
      {passkeys.status === "ready" && passkeys.data.length > 0 && (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Passkey</th>
                <th>Last used</th>
                <th>
                  <span className="visually-hidden">Remove</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {passkeys.data.map((passkey) => (
                <PasskeyRow key={passkey.id} passkey={passkey} onRemoved={reload} />
              ))}
            </tbody>
          </table>
        </div>
      )}
      {passkeys.status === "ready" && passkeys.data.length === 1 && (
        <p className="muted small">Add a second one, on another device, in case you lose this one.</p>
      )}
      <form className="stack" onSubmit={(event) => void onSubmit(event)}>
        <label>
          Name
          <input name="name" placeholder="Phone" maxLength={100} required />
        </label>
        <label>
          Password
          <input name="password" type="password" autoComplete="current-password" required />
        </label>
        <div className="row">
          <button type="submit" disabled={pending}>
            Add passkey
          </button>
          {added === "first" && <span role="status">Added. Your other devices are signed out.</span>}
          {added === "more" && <span role="status">Added.</span>}
        </div>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </form>
    </div>
  );
}

function PasskeyRow({ passkey, onRemoved }: { passkey: PasskeyInfo; onRemoved: () => void }) {
  const [confirming, setConfirming] = useState(false);
  const { pending, error, onSubmit } = useSubmit(async (form) => {
    const input: RemovePasskey = { password: value(form, "password") };
    await api<void>(`/me/passkeys/${encodeURIComponent(passkey.id)}`, json("DELETE", input));
    onRemoved();
    return null;
  });
  return (
    <tr>
      <td>
        {passkey.name}
        <div className="muted small">Added {formatDateTime(passkey.created_at)}</div>
      </td>
      <td>{passkey.last_used_at === null ? "Never" : formatDateTime(passkey.last_used_at)}</td>
      <td>
        {confirming ? (
          <form className="stack" onSubmit={(event) => void onSubmit(event)}>
            <input
              name="password"
              type="password"
              aria-label={`Password, to remove ${passkey.name}`}
              placeholder="Password"
              autoComplete="current-password"
              required
            />
            <button type="submit" className="danger" disabled={pending}>
              Remove
            </button>
            <p className="muted small">
              Locked machines accept it until <code>director-machine lock on</code> runs there.
            </p>
          </form>
        ) : (
          <button type="button" onClick={() => setConfirming(true)}>
            Remove
          </button>
        )}
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </td>
    </tr>
  );
}

function Logins() {
  const [logins, reload] = useLoad<Login[]>("/me/logins");
  if (logins.status === "loading") return <p className="muted">Loading…</p>;
  if (logins.status === "error") {
    return (
      <div>
        <p role="alert" className="error">
          Couldn't load sign-ins: {logins.message}
        </p>
        <button type="button" onClick={reload}>
          Retry
        </button>
      </div>
    );
  }
  return (
    <div className="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Device</th>
            <th>Last used</th>
            <th>
              <span className="visually-hidden">Sign out</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {logins.data.map((login) => (
            <LoginRow key={login.id} login={login} onSignedOut={reload} />
          ))}
        </tbody>
      </table>
    </div>
  );
}

function LoginRow({ login, onSignedOut }: { login: Login; onSignedOut: () => void }) {
  const navigate = useNavigate();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function signOut() {
    setPending(true);
    setError(null);
    try {
      await api<void>(`/me/logins/${encodeURIComponent(login.id)}`, { method: "DELETE" });
    } catch (cause) {
      setError(errorText(cause));
      setPending(false);
      return;
    }
    // That was this browser's own login: nothing here is signed in any more.
    if (login.current) void navigate("/signin");
    else onSignedOut();
  }
  return (
    <tr>
      <td>
        {login.user_agent ?? <span className="muted">Unknown device</span>}
        {login.current && <span className="tag">this device</span>}
        <div className="muted small">Signed in {formatDateTime(login.created_at)}</div>
      </td>
      <td>{formatDateTime(login.last_seen_at)}</td>
      <td>
        <button type="button" onClick={() => void signOut()} disabled={pending}>
          Sign out
        </button>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </td>
    </tr>
  );
}

const MODES: { id: Theme; label: string }[] = [
  { id: "system", label: "System" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

const TOOL_STYLE_OPTIONS: { id: ToolStyle; label: string }[] = [
  { id: "fill", label: "Whole block" },
  { id: "outline", label: "Outline only" },
];

const USER_STYLE_OPTIONS: { id: UserStyle; label: string }[] = [
  { id: "bubble", label: "Blue bubble" },
  { id: "outline", label: "Accent outline" },
];

/** Settings of this device, not of the account: they live in the browser and apply at once. */
function AppearanceSettings() {
  const prefs = usePrefs();
  const mode = shownMode(prefs.theme);
  const accent = ACCENTS.find((a) => a.id === prefs.accent);
  return (
    <>
      <p className="muted small">Saved on this device.</p>
      <Segmented
        legend="Mode"
        name="theme"
        options={MODES}
        value={prefs.theme}
        onChange={(theme) => setPrefs({ theme })}
      />
      <PalettePicker mode="dark" selected={prefs.darkPalette} accentFill={accent?.dark} />
      <PalettePicker mode="light" selected={prefs.lightPalette} accentFill={accent?.light} />
      <fieldset className="setting">
        <legend>Accent</legend>
        <div className="accents">
          {ACCENTS.map((option) => (
            <label key={option.id} title={option.label}>
              <input
                type="radio"
                name="accent"
                checked={prefs.accent === option.id}
                onChange={() => setPrefs({ accent: option.id })}
              />
              <span className="accent-dot" style={{ background: mode === "light" ? option.light : option.dark }} />
              {option.label}
            </label>
          ))}
        </div>
      </fieldset>
      <Segmented
        legend="Tool calls: green or red"
        name="tool-style"
        options={TOOL_STYLE_OPTIONS}
        value={prefs.toolStyle}
        onChange={(toolStyle) => setPrefs({ toolStyle })}
      />
      <Segmented
        legend="Your messages"
        name="user-style"
        options={USER_STYLE_OPTIONS}
        value={prefs.userStyle}
        onChange={(userStyle) => setPrefs({ userStyle })}
      />
      <div className="setting">
        <label htmlFor="chat-width">Chat width</label>
        <div className="range-row">
          <input
            id="chat-width"
            type="range"
            min={CHAT_WIDTH.min}
            max={CHAT_WIDTH.max}
            step={CHAT_WIDTH.step}
            value={prefs.chatWidth}
            onChange={(event) => setPrefs({ chatWidth: event.target.valueAsNumber })}
          />
          <output htmlFor="chat-width">{prefs.chatWidth} rem</output>
        </div>
      </div>
    </>
  );
}

/** A setting with a few choices, drawn as a row of buttons. */
function Segmented<T extends string>({
  legend,
  name,
  options,
  value,
  onChange,
}: {
  legend: string;
  name: string;
  options: readonly { id: T; label: string }[];
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <fieldset className="setting">
      <legend>{legend}</legend>
      <div className="segmented">
        {options.map((option) => (
          <label key={option.id}>
            <input type="radio" name={name} checked={value === option.id} onChange={() => onChange(option.id)} />
            {option.label}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

function PalettePicker({ mode, selected, accentFill }: { mode: ThemeMode; selected: string; accentFill?: string }) {
  return (
    <fieldset className="setting">
      <legend>{mode === "dark" ? "Dark palette" : "Light palette"}</legend>
      <div className="palettes">
        {PALETTES.filter((palette) => palette.mode === mode).map((palette) => (
          <label key={palette.id}>
            <input
              type="radio"
              name={`${mode}-palette`}
              checked={selected === palette.id}
              onChange={() => setPrefs(mode === "dark" ? { darkPalette: palette.id } : { lightPalette: palette.id })}
            />
            <PalettePreview palette={palette} accentFill={accentFill} />
            {palette.label}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

/** A thumbnail of the frame in `palette`: a bar, the page, a line of text and the accent. */
function PalettePreview({ palette, accentFill }: { palette: Palette; accentFill?: string }) {
  const { colors } = palette;
  return (
    <span className="preview" aria-hidden="true" style={{ background: colors.bg, borderColor: colors["line-strong"] }}>
      <span className="preview-bar" style={{ background: colors.surface, borderColor: colors.line }} />
      <span className="preview-text" style={{ background: colors.fg }} />
      <span className="preview-text short" style={{ background: colors["fg-muted"] }} />
      <span className="preview-dot" style={{ background: accentFill }} />
    </span>
  );
}
