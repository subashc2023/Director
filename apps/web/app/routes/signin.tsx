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
import { deviceKind, passkeyHelp } from "../passkey-help";
import type { Route } from "./+types/signin";

export async function clientLoader({ request }: Route.ClientLoaderArgs) {
  const next = safeNext(new URL(request.url).searchParams.get("next"));
  const auth = await api<AuthState>("/auth");
  if (auth.needs_setup) throw redirect("/setup");
  if (auth.user !== null) throw redirect(next);
  return { next, signUpOpen: auth.sign_up_open, resume: savedAttempt() };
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
  if (answer.step === "passkey") {
    const { step: _, ...attempt } = answer;
    saveAttempt(attempt);
    return { passkey: attempt };
  }
  return redirect(safeNext(formText(form, "next")));
}

type PasskeyAttempt = Omit<Extract<SignInAnswer, { step: "passkey" }>, "step">;

/**
 * Where the passkey step waits across a reload: Safari may drop the tab while its user turns on
 * a passkey provider in Settings (`plans/sign-in-anywhere.md`, piece 2).
 */
const SAVED = "director.signin.passkey";
/** Just under the daemon's 10 minutes for an attempt. */
const SAVED_FOR_MS = 9 * 60 * 1000;

function saveAttempt(attempt: PasskeyAttempt) {
  sessionStorage.setItem(SAVED, JSON.stringify({ attempt, saved: Date.now() }));
}

function savedAttempt(): PasskeyAttempt | null {
  try {
    const saved = JSON.parse(sessionStorage.getItem(SAVED) ?? "null") as { attempt: PasskeyAttempt; saved: number } | null;
    if (saved !== null && Date.now() - saved.saved < SAVED_FOR_MS) return saved.attempt;
  } catch {
    // Unreadable: start over.
  }
  forgetAttempt();
  return null;
}

function forgetAttempt() {
  sessionStorage.removeItem(SAVED);
}

export default function SignInPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  const passkey =
    actionData !== undefined && "passkey" in actionData ? (actionData.passkey ?? null) : loaderData.resume;
  if (passkey !== null) return <PasskeyStep attempt={passkey} next={loaderData.next} />;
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
 * button, since Safari asks the authenticator only after a tap. When the browser's passkey sheet
 * fails or is cancelled, the attempt is still good: the page says what to turn on for the
 * account's providers on this device, and Try again asks once more. An answer the daemon
 * refuses spends the attempt, and the user starts over.
 */
function PasskeyStep({ attempt, next }: { attempt: PasskeyAttempt; next: string }) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [stuck, setStuck] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function signIn() {
    setBusy(true);
    setError(null);
    let credential;
    try {
      credential = await getPasskey(attempt.options);
    } catch {
      setStuck(true);
      setBusy(false);
      return;
    }
    try {
      const input: SignInPasskey = { attempt: attempt.attempt, credential };
      await api<User>("/auth/signin/passkey", json("POST", input));
    } catch (cause) {
      forgetAttempt();
      setError(errorText(cause));
      setBusy(false);
      return;
    }
    forgetAttempt();
    void navigate(next);
  }
  const help = stuck ? passkeyHelp(attempt.providers, deviceKind(navigator.userAgent, navigator.maxTouchPoints)) : [];
  return (
    <main className="auth">
      <div className="card">
        <h1>Sign in to Director</h1>
        <p className="muted">Your password is right. Now your passkey.</p>
        {attempt.providers.length > 0 && (
          <p className="muted small">Your passkeys: {attempt.providers.join(", ")}</p>
        )}
        {stuck && (
          <div role="status">
            <p>
              <strong>Can't use your passkey?</strong>
            </p>
            <ul className="small">
              {help.map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
          </div>
        )}
        {error !== null && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        {error === null && (
          <button type="button" className="primary" disabled={busy} autoFocus onClick={() => void signIn()}>
            {busy ? "Waiting for your passkey…" : stuck ? "Try again" : "Continue with passkey"}
          </button>
        )}
        <Link to={`/signin?next=${encodeURIComponent(next)}`} reloadDocument onClick={forgetAttempt}>
          Start over
        </Link>
      </div>
    </main>
  );
}
