import { useRef, useState } from "react";
import { useNavigate, useRevalidator } from "react-router";
import { api, json } from "./api";
import { PASSWORD } from "./auth";
import type { AddingPasskey } from "./bindings/AddingPasskey";
import type { AddPasskey } from "./bindings/AddPasskey";
import type { ChangePassword } from "./bindings/ChangePassword";
import type { DeleteAccount } from "./bindings/DeleteAccount";
import type { FinishPasskey } from "./bindings/FinishPasskey";
import type { Login } from "./bindings/Login";
import type { PasskeyInfo } from "./bindings/PasskeyInfo";
import type { RemovePasskey } from "./bindings/RemovePasskey";
import type { UpdateProfile } from "./bindings/UpdateProfile";
import type { User } from "./bindings/User";
import { errorText, Loaded, useLoad } from "./load";
import type { AuthState } from "./bindings/AuthState";
import type { CheckedPasskey } from "./bindings/CheckedPasskey";
import type { EmailSignIn as EmailSignInInput } from "./bindings/EmailSignIn";
import { Switch } from "./switch";
import type { PasskeyCheck } from "./bindings/PasskeyCheck";
import { aaguidOf, createPasskey, getPasskey, isAlreadyThere, madeOnPhone } from "./passkey";
import { usePage } from "./shell-state";
import { formatDateTime } from "./format";
import { useSubmit, value } from "./form";

/** Settings → Profile: the account's name, its data as a file, and deleting it. */
export function ProfileSettings({ user, serverOwner }: { user: User; serverOwner: boolean }) {
  return (
    <>
      <section>
        <ProfileForm user={user} />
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

/**
 * Settings → Security: the password, passkeys and email sign-in, and the browsers signed in.
 * `passkeys`: the domain passkeys work at, if the server offers them.
 */
export function SecuritySettings({ passkeys }: { passkeys: string | null }) {
  return (
    <>
      <LimitedNote />
      <section>
        <h3>Password</h3>
        <PasswordForm />
      </section>
      <section>
        <h3>Passkeys</h3>
        <Passkeys domain={passkeys} />
        <EmailSignIn />
      </section>
      <section>
        <h3>Sign-ins</h3>
        <Logins />
      </section>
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
 * The account's passkeys, where each lives and was used, and adding or removing one, each with
 * the password. With any, signing in takes the password and then a passkey; the first one added
 * signs out the other devices. Add a phone goes straight to the browser's phone sheet
 * (`plans/sign-in-anywhere.md`, piece 3). Passkeys work only on a page at `domain`, the server's
 * own; `null`: the server can't offer them.
 */
function Passkeys({ domain }: { domain: string | null }) {
  const { limited } = usePage();
  const [passkeys, reload] = useLoad<PasskeyInfo[]>("/me/passkeys");
  const [added, setAdded] = useState<"first" | "more" | "phone" | "there" | null>(null);
  // Which button sent the form.
  const phone = useRef(false);
  const { pending, error, onSubmit } = useSubmit(async (form) => {
    const first = passkeys.status === "ready" && passkeys.data.length === 0;
    const toPhone = phone.current;
    setAdded(null);
    const password = value(form, "password");
    const start: AddPasskey = { password: password === "" ? null : password };
    const adding = await api<AddingPasskey>("/me/passkeys", json("POST", start));
    let credential: RegistrationResponseJSON;
    try {
      credential = await createPasskey(adding.options, { phone: toPhone });
    } catch (cause) {
      if (!isAlreadyThere(cause)) throw cause;
      setAdded("there");
      return null;
    }
    const finish: FinishPasskey = {
      registration: adding.registration,
      name: value(form, "name"),
      credential,
      aaguid: aaguidOf(credential),
      on_phone: madeOnPhone(credential),
    };
    await api<PasskeyInfo>("/me/passkeys/finish", json("POST", finish));
    form.reset();
    setAdded(first ? "first" : toPhone ? "phone" : "more");
    reload();
    return null;
  });
  const onPhone = passkeys.status === "ready" && passkeys.data.some((passkey) => passkey.on_phone);
  if (domain === null) {
    return <p className="muted small">Unavailable: the server's address needs a domain name.</p>;
  }
  if (window.location.hostname !== domain) {
    return (
      <p className="muted small">
        Open this page at <code>{domain}</code> to manage passkeys.
      </p>
    );
  }
  return (
    <div className="stack wide">
      <p className="muted small">A second sign-in step after your password.</p>
      <Loaded what="passkeys" state={passkeys} retry={reload} />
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
      {passkeys.status === "ready" && passkeys.data.length > 0 && !onPhone && (
        <p className="muted small">No phone has used one yet.</p>
      )}
      {passkeys.status === "ready" && passkeys.data.length === 1 && onPhone && (
        <p className="muted small">Add a backup on another device.</p>
      )}
      <form className="stack" onSubmit={(event) => void onSubmit(event)}>
        <label>
          Name
          <input name="name" placeholder="Phone" maxLength={100} required />
        </label>
        <label>
          Password
          <input name="password" type="password" autoComplete="current-password" />
        </label>
        {limited && <p className="muted small">Not needed within 10 minutes of signing in.</p>}
        <div className="row">
          <button type="submit" disabled={pending} onClick={() => (phone.current = false)}>
            Add passkey
          </button>
          <button type="submit" disabled={pending} onClick={() => (phone.current = true)}>
            Add a phone
          </button>
          {added === "first" && <span role="status">Added. Other devices were signed out.</span>}
          {added === "more" && <span role="status">Added.</span>}
          {added === "phone" && <span role="status">Added. Your phone can sign in.</span>}
          {added === "there" && <span role="status">That device has one already.</span>}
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

/**
 * Whether a sign-in may be approved by email, on a server that sends it
 * (`plans/sign-in-anywhere.md`, piece 5). Changing it takes a full login.
 */
function EmailSignIn() {
  const [auth, reload] = useLoad<AuthState>("/auth");
  const [error, setError] = useState<string | null>(null);
  if (auth.status !== "ready" || auth.data.email_sign_in === null) return null;
  async function set(on: boolean) {
    setError(null);
    try {
      const input: EmailSignInInput = { on };
      await api<void>("/me/email-sign-in", json("PUT", input));
      reload();
    } catch (cause) {
      setError(errorText(cause));
    }
  }
  return (
    <div className="stack">
      <Switch checked={auth.data.email_sign_in} onChange={(on) => void set(on)}>
        Sign in by email
      </Switch>
      <p className="muted small">When no passkey is at hand, an emailed link lets you in.</p>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </div>
  );
}

/** On a limited login, why the security settings below refuse. */
function LimitedNote() {
  const { limited } = usePage();
  if (!limited) return null;
  return <p className="muted small">Signed in without a passkey here: security settings are locked.</p>;
}

function PasskeyRow({ passkey, onRemoved }: { passkey: PasskeyInfo; onRemoved: () => void }) {
  const [confirming, setConfirming] = useState(false);
  const [keeping, setKeeping] = useState<string | null>(null);
  /** Trusts this waiting passkey, with a tap of one already trusted. */
  async function keep() {
    setKeeping("Waiting for your passkey…");
    try {
      const check = await api<PasskeyCheck>("/me/passkey-check", { method: "POST" });
      const credential = await getPasskey(check.options);
      const input: CheckedPasskey = { check: check.check, credential };
      await api<void>(`/me/passkeys/${encodeURIComponent(passkey.id)}/keep`, json("POST", input));
      setKeeping(null);
      onRemoved();
    } catch (cause) {
      setKeeping(cause instanceof DOMException ? "Not kept." : errorText(cause));
    }
  }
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
        <span className="tag">{passkey.waiting ? "Waiting" : passkey.synced ? "Syncs" : "This device only"}</span>
        {passkey.added_how !== null && passkey.waiting && <div className="small">{passkey.added_how}</div>}
        <div className="muted small">
          {passkey.provider !== null && `${passkey.provider} · `}
          Added {formatDateTime(passkey.created_at)}
          {passkey.added_on !== null && ` on ${passkey.added_on}`}
        </div>
      </td>
      <td>
        {passkey.last_used_at === null ? "Never" : formatDateTime(passkey.last_used_at)}
        {passkey.last_used_on !== null && <div className="muted small">{passkey.last_used_on}</div>}
      </td>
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
              Locked machines accept it until you rerun <code>director-machine lock on</code> on them.
            </p>
          </form>
        ) : (
          <div className="row">
            {passkey.waiting && (
              <button type="button" onClick={() => void keep()}>
                Keep
              </button>
            )}
            <button type="button" onClick={() => setConfirming(true)}>
              Remove
            </button>
          </div>
        )}
        {keeping !== null && <p className="muted small">{keeping}</p>}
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
  if (logins.status !== "ready") return <Loaded what="sign-ins" state={logins} retry={reload} />;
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
        {login.device !== null || login.user_agent !== null ? (
          <span title={login.user_agent ?? undefined}>{login.device ?? login.user_agent}</span>
        ) : (
          <span className="muted">Unknown device</span>
        )}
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
