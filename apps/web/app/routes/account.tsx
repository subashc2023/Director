import { useEffect, useRef } from "react";
import { redirect, useFetcher } from "react-router";
import { api, json } from "../api";
import { formText, PASSWORD, refusal } from "../auth";
import type { ChangePassword } from "../bindings/ChangePassword";
import type { Login } from "../bindings/Login";
import type { UpdateProfile } from "../bindings/UpdateProfile";
import type { User } from "../bindings/User";
import { RouteError } from "../load";
import { formatDateTime } from "../usage";
import type { Route } from "./+types/account";

export const handle = { title: "Account" };

export async function clientLoader() {
  const [user, logins] = await Promise.all([api<User>("/me"), api<Login[]>("/me/logins")]);
  return { user, logins };
}

/** The three forms on the page each post an `intent`; `error` is what to show beside that form. */
export async function clientAction({ request }: Route.ClientActionArgs) {
  const form = await request.formData();
  const intent = formText(form, "intent");
  try {
    switch (intent) {
      case "profile": {
        const input: UpdateProfile = { name: formText(form, "name") };
        await api<User>("/me", json("PATCH", input));
        break;
      }
      case "password": {
        const next = formText(form, "new_password");
        if (next !== formText(form, "confirm")) return { intent, error: "The two new passwords differ." };
        const input: ChangePassword = { current_password: formText(form, "current_password"), new_password: next };
        await api<void>("/me/password", json("POST", input));
        break;
      }
      case "signout": {
        await api<void>(`/me/logins/${encodeURIComponent(formText(form, "id"))}`, { method: "DELETE" });
        // That was this browser's own login: nothing here is signed in any more.
        if (formText(form, "current") === "yes") return redirect("/signin");
        break;
      }
      default:
        throw new Error(`Unknown account action: ${intent}`);
    }
  } catch (cause) {
    return { intent, error: refusal(cause) };
  }
  return { intent, error: null };
}

export default function Account({ loaderData }: Route.ComponentProps) {
  const { user, logins } = loaderData;
  return (
    <>
      <section>
        <h2>Profile</h2>
        <ProfileForm user={user} />
      </section>
      <section>
        <h2>Change password</h2>
        <PasswordForm />
      </section>
      <section className="wide">
        <h2>Sign-ins</h2>
        <p className="muted">Browsers and apps signed in to this account.</p>
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Device</th>
                <th>Signed in</th>
                <th>Last used</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {logins.map((login) => (
                <LoginRow key={login.id} login={login} />
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </>
  );
}

function ProfileForm({ user }: { user: User }) {
  const fetcher = useFetcher<typeof clientAction>();
  const saved = fetcher.state === "idle" && fetcher.data?.intent === "profile" && fetcher.data.error === null;
  return (
    <fetcher.Form method="post" className="stack">
      <input type="hidden" name="intent" value="profile" />
      <label>
        Name
        <input name="name" defaultValue={user.name} autoComplete="name" required />
      </label>
      <label>
        Email
        <input value={user.email} readOnly />
      </label>
      <div className="row">
        <button type="submit" disabled={fetcher.state !== "idle"}>
          Save
        </button>
        {saved && <span role="status">Saved.</span>}
      </div>
      <FormError data={fetcher.data} intent="profile" />
    </fetcher.Form>
  );
}

function PasswordForm() {
  const fetcher = useFetcher<typeof clientAction>();
  const form = useRef<HTMLFormElement>(null);
  const saved = fetcher.state === "idle" && fetcher.data?.intent === "password" && fetcher.data.error === null;
  useEffect(() => {
    if (saved) form.current?.reset();
  }, [saved]);
  return (
    <fetcher.Form method="post" ref={form} className="stack">
      <input type="hidden" name="intent" value="password" />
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
      <p className="muted">Changing it signs out every other browser.</p>
      <div className="row">
        <button type="submit" disabled={fetcher.state !== "idle"}>
          Change password
        </button>
        {saved && <span role="status">Password changed.</span>}
      </div>
      <FormError data={fetcher.data} intent="password" />
    </fetcher.Form>
  );
}

function LoginRow({ login }: { login: Login }) {
  const fetcher = useFetcher<typeof clientAction>();
  return (
    <tr>
      <td>
        {login.user_agent ?? <span className="muted">unknown device</span>}
        {login.current && <span className="tag">this device</span>}
      </td>
      <td>{formatDateTime(login.created_at)}</td>
      <td>{formatDateTime(login.last_seen_at)}</td>
      <td>
        <fetcher.Form method="post">
          <input type="hidden" name="intent" value="signout" />
          <input type="hidden" name="id" value={login.id} />
          <input type="hidden" name="current" value={login.current ? "yes" : "no"} />
          <button type="submit" disabled={fetcher.state !== "idle"}>
            Sign out
          </button>
          <FormError data={fetcher.data} intent="signout" />
        </fetcher.Form>
      </td>
    </tr>
  );
}

function FormError({ data, intent }: { data: { intent: string; error: string | null } | undefined; intent: string }) {
  if (data?.intent !== intent || data.error === null) return null;
  return (
    <p role="alert" className="error">
      {data.error}
    </p>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Account" error={error} />;
}
