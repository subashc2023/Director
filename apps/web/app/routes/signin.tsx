import { Form, Link, redirect, useNavigation } from "react-router";
import { api, json } from "../api";
import { formText, refusal, safeNext } from "../auth";
import type { AuthState } from "../bindings/AuthState";
import type { SignIn } from "../bindings/SignIn";
import type { User } from "../bindings/User";
import type { Route } from "./+types/signin";

export async function clientLoader({ request }: Route.ClientLoaderArgs) {
  const next = safeNext(new URL(request.url).searchParams.get("next"));
  const auth = await api<AuthState>("/auth");
  if (auth.needs_setup) throw redirect("/setup");
  if (auth.user !== null) throw redirect(next);
  return { next, signUpOpen: auth.sign_up_open };
}

export async function clientAction({ request }: Route.ClientActionArgs) {
  const form = await request.formData();
  const input: SignIn = { email: formText(form, "email"), password: formText(form, "password") };
  try {
    await api<User>("/auth/signin", json("POST", input));
  } catch (cause) {
    return { error: refusal(cause) };
  }
  return redirect(safeNext(formText(form, "next")));
}

export default function SignInPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  return (
    <main className="auth">
      <Form method="post" className="card">
        <h1>Sign in to Director</h1>
        <input type="hidden" name="next" value={loaderData.next} />
        <label>
          Email
          <input name="email" type="email" autoComplete="username" required autoFocus />
        </label>
        <label>
          Password
          <input name="password" type="password" autoComplete="current-password" required />
        </label>
        {actionData?.error && (
          <p role="alert" className="error">
            {actionData.error}
          </p>
        )}
        <button type="submit" className="primary" disabled={busy}>
          {busy ? "Signing in…" : "Sign in"}
        </button>
        {loaderData.signUpOpen && <Link to="/setup">No account yet? Create one</Link>}
      </Form>
    </main>
  );
}
