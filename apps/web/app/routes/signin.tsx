import { useState } from "react";
import { Form, Link, redirect, useNavigate, useNavigation } from "react-router";
import { api, json } from "../api";
import { formText, refusal, safeNext } from "../auth";
import type { AuthState } from "../bindings/AuthState";
import type { SignIn } from "../bindings/SignIn";
import type { SignInAnswer } from "../bindings/SignInAnswer";
import type { SignInPasskey } from "../bindings/SignInPasskey";
import type { User } from "../bindings/User";
import { errorText } from "../load";
import { getPasskey } from "../passkey";
import type { Route } from "./+types/signin";

export async function clientLoader({ request }: Route.ClientLoaderArgs) {
  const next = safeNext(new URL(request.url).searchParams.get("next"));
  const auth = await api<AuthState>("/auth");
  if (auth.needs_setup) throw redirect("/setup");
  if (auth.user !== null) throw redirect(next);
  return { next, signUpOpen: auth.sign_up_open };
}

/** The password; for an account with passkeys, its answer is the passkey step instead. */
export async function clientAction({ request }: Route.ClientActionArgs) {
  const form = await request.formData();
  const input: SignIn = { email: formText(form, "email"), password: formText(form, "password") };
  let answer: SignInAnswer;
  try {
    answer = await api<SignInAnswer>("/auth/signin", json("POST", input));
  } catch (cause) {
    return { error: refusal(cause) };
  }
  if (answer.step === "passkey") return { passkey: { attempt: answer.attempt, options: answer.options } };
  return redirect(safeNext(formText(form, "next")));
}

type PasskeyAttempt = Extract<SignInAnswer, { step: "passkey" }>;

export default function SignInPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  const passkey = actionData !== undefined && "passkey" in actionData ? actionData.passkey : undefined;
  if (passkey !== undefined) return <PasskeyStep attempt={passkey} next={loaderData.next} />;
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

/**
 * The second step, after a right password: the account's passkey signs the attempt. It's a
 * button, since Safari asks the authenticator only after a tap. An attempt works once, so after
 * a failure the user starts over.
 */
function PasskeyStep({ attempt, next }: { attempt: Omit<PasskeyAttempt, "step">; next: string }) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function signIn() {
    setBusy(true);
    setError(null);
    try {
      const credential = await getPasskey(attempt.options);
      const input: SignInPasskey = { attempt: attempt.attempt, credential };
      await api<User>("/auth/signin/passkey", json("POST", input));
    } catch (cause) {
      setError(errorText(cause));
      setBusy(false);
      return;
    }
    void navigate(next);
  }
  return (
    <main className="auth">
      <div className="card">
        <h1>Sign in to Director</h1>
        <p className="muted">Your password is right. Now your passkey.</p>
        {error !== null && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        <button type="button" className="primary" disabled={busy} autoFocus onClick={() => void signIn()}>
          {busy ? "Waiting for your passkey…" : "Continue with passkey"}
        </button>
        <Link to={`/signin?next=${encodeURIComponent(next)}`} reloadDocument>
          Start over
        </Link>
      </div>
    </main>
  );
}
