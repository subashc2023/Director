import { Form, Link, redirect, useNavigation } from "react-router";
import { api, json } from "../api";
import { formText, PASSWORD, refusal } from "../auth";
import type { AuthState } from "../bindings/AuthState";
import type { SignUp } from "../bindings/SignUp";
import type { User } from "../bindings/User";
import type { Route } from "./+types/setup";

/**
 * Making an account without an invite: the owner's, before any account exists, and anyone's
 * where sign-up is open (`DIRECTOR_SIGNUP=open`). Otherwise this page leaves.
 */
export async function clientLoader() {
  const auth = await api<AuthState>("/auth");
  if (auth.user !== null) throw redirect("/chat");
  if (!auth.sign_up_open) throw redirect("/signin");
  return { owner: auth.needs_setup };
}

export async function clientAction({ request }: Route.ClientActionArgs) {
  const form = await request.formData();
  const password = formText(form, "password");
  if (password !== formText(form, "confirm")) return { error: "The two passwords differ." };
  const input: SignUp = { name: formText(form, "name"), email: formText(form, "email"), password };
  try {
    await api<User>("/auth/signup", json("POST", input));
  } catch (cause) {
    return { error: refusal(cause) };
  }
  return redirect("/chat");
}

export default function SetupPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  const { owner } = loaderData;
  return (
    <main className="auth">
      <Form method="post" className="card">
        <h1>{owner ? "Welcome to Director" : "Create your Director account"}</h1>
        <p className="muted">
          {owner && "Create the owner account. "}Nothing is emailed: the email is only your sign-in name.
        </p>
        <label>
          Name
          <input name="name" autoComplete="name" required autoFocus />
        </label>
        <label>
          Email
          <input name="email" type="email" autoComplete="username" required />
        </label>
        <label>
          Password
          <input
            name="password"
            type="password"
            autoComplete="new-password"
            required
            minLength={PASSWORD.min}
            maxLength={PASSWORD.max}
          />
          <small className="muted">At least {PASSWORD.min} characters. A passphrase works well.</small>
        </label>
        <label>
          Confirm password
          <input
            name="confirm"
            type="password"
            autoComplete="new-password"
            required
            minLength={PASSWORD.min}
            maxLength={PASSWORD.max}
          />
        </label>
        {actionData?.error && (
          <p role="alert" className="error">
            {actionData.error}
          </p>
        )}
        <button type="submit" className="primary" disabled={busy}>
          {busy ? "Creating…" : "Create account"}
        </button>
        {!owner && <Link to="/signin">Have an account? Sign in</Link>}
      </Form>
    </main>
  );
}
