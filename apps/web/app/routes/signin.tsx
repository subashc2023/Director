import { useEffect, useState } from "react";
import { Form, Link, redirect, useNavigate, useNavigation } from "react-router";
import { api, ApiError, json } from "../api";
import { formText, refusal, safeNext } from "../auth";
import type { AskApproval } from "../bindings/AskApproval";
import type { AskedApproval } from "../bindings/AskedApproval";
import type { AuthState } from "../bindings/AuthState";
import type { By } from "../bindings/By";
import type { SignIn } from "../bindings/SignIn";
import type { SignInAnswer } from "../bindings/SignInAnswer";
import type { SignInPasskey } from "../bindings/SignInPasskey";
import type { User } from "../bindings/User";
import type { WaitApproval } from "../bindings/WaitApproval";
import { errorText } from "../load";
import { getPasskey } from "../passkey";
import { deviceKind, passkeyHelp } from "../passkey-help";
import type { Route } from "./+types/signin";

export async function clientLoader({ request }: Route.ClientLoaderArgs) {
  const next = safeNext(new URL(request.url).searchParams.get("next"));
  const auth = await api<AuthState>("/auth");
  if (auth.needs_setup) throw redirect("/setup");
  if (auth.user !== null) throw redirect(next);
  return { next, signUpOpen: auth.sign_up_open, resume: savedAttempt(), asked: savedRequest() };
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
    const saved = JSON.parse(sessionStorage.getItem(SAVED) ?? "null") as {
      attempt: PasskeyAttempt;
      saved: number;
    } | null;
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

/** Where a request waiting for approval is kept across a reload, as the attempt is. */
const ASKED = "director.signin.asked";
/** Just under the daemon's 15 minutes for a request. */
const ASKED_FOR_MS = 14 * 60 * 1000;

/** A request waiting, and who approves it. */
type Asked = AskedApproval & { by: By };

function saveRequest(asked: Asked) {
  sessionStorage.setItem(ASKED, JSON.stringify({ asked, saved: Date.now() }));
}

function savedRequest(): Asked | null {
  try {
    const saved = JSON.parse(sessionStorage.getItem(ASKED) ?? "null") as { asked: Asked; saved: number } | null;
    if (saved !== null && Date.now() - saved.saved < ASKED_FOR_MS) return saved.asked;
  } catch {
    // Unreadable: start over.
  }
  forgetRequest();
  return null;
}

function forgetRequest() {
  sessionStorage.removeItem(ASKED);
}

export default function SignInPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  const passkey =
    actionData !== undefined && "passkey" in actionData ? (actionData.passkey ?? null) : loaderData.resume;
  const [asked, setAsked] = useState<Asked | null>(loaderData.asked);
  if (asked !== null) return <WaitingStep asked={asked} next={loaderData.next} />;
  if (passkey !== null) return <PasskeyStep attempt={passkey} next={loaderData.next} onAsked={setAsked} />;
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
function PasskeyStep({
  attempt,
  next,
  onAsked,
}: {
  attempt: PasskeyAttempt;
  next: string;
  onAsked: (asked: Asked) => void;
}) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [stuck, setStuck] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function signIn() {
    setBusy(true);
    setError(null);
    let credential: AuthenticationResponseJSON;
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
  /** Asks a signed-in device, or the account's email, to let this one in (pieces 4 and 5). */
  async function ask(by: By) {
    setBusy(true);
    setError(null);
    try {
      const input: AskApproval = { attempt: attempt.attempt, by };
      const answer = await api<AskedApproval>("/auth/signin/approval", json("POST", input));
      const asked = { ...answer, by };
      forgetAttempt();
      saveRequest(asked);
      onAsked(asked);
    } catch (cause) {
      setError(errorText(cause));
      setBusy(false);
    }
  }
  const help = stuck ? passkeyHelp(attempt.providers, deviceKind(navigator.userAgent, navigator.maxTouchPoints)) : [];
  return (
    <main className="auth">
      <div className="card">
        <h1>Sign in to Director</h1>
        <p className="muted">Your password is right. Now your passkey.</p>
        {attempt.providers.length > 0 && <p className="muted small">Your passkeys: {attempt.providers.join(", ")}</p>}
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
        {error === null && attempt.approve && (
          <button type="button" disabled={busy} onClick={() => void ask("device")}>
            Approve on another device
          </button>
        )}
        {error === null && attempt.email && (
          <button type="button" disabled={busy} onClick={() => void ask("email")}>
            Email me a link
          </button>
        )}
        <Link to={`/signin?next=${encodeURIComponent(next)}`} reloadDocument onClick={forgetAttempt}>
          Start over
        </Link>
      </div>
    </main>
  );
}

/**
 * Waiting for a signed-in device to approve: the number to pick there, while the page long-polls
 * (up to 25 seconds a call). Approved, it signs in with a limited login; denied or expired, it
 * says so. The request is kept across a reload.
 */
function WaitingStep({ asked, next }: { asked: Asked; next: string }) {
  const navigate = useNavigate();
  const [ended, setEnded] = useState<string | null>(null);
  useEffect(() => {
    let stopped = false;
    async function poll() {
      const input: WaitApproval = { request: asked.request };
      while (!stopped) {
        try {
          const answer = await api<User | Record<string, never>>(
            "/auth/signin/approval/wait",
            json("POST", input),
            40_000,
          );
          if ("id" in answer) {
            forgetRequest();
            void navigate(next);
            return;
          }
        } catch (cause) {
          if (cause instanceof ApiError) {
            forgetRequest();
            // An email's link opened in this browser signed it in already.
            const auth = await api<AuthState>("/auth").catch(() => null);
            if (auth?.user != null) {
              void navigate(next);
              return;
            }
            setEnded(
              cause.status === 410
                ? "Denied, or too late. If that wasn't you, someone has your password."
                : errorText(cause),
            );
            return;
          }
          // No answer: the phone slept, or the network dropped. Ask again shortly.
          await new Promise((resume) => setTimeout(resume, 2000));
        }
      }
    }
    void poll();
    return () => {
      stopped = true;
    };
  }, [asked, navigate, next]);
  return (
    <main className="auth">
      <div className="card">
        <h1>Sign in to Director</h1>
        {ended === null ? (
          <>
            <p className="muted">
              {asked.by === "email" ? "Open the email we sent, and pick" : "On a signed-in device, pick"}
            </p>
            <p className="approval-number" aria-live="polite">
              {asked.number}
            </p>
            <p className="muted small">Waiting…</p>
          </>
        ) : (
          <p role="alert" className="error">
            {ended}
          </p>
        )}
        <Link to={`/signin?next=${encodeURIComponent(next)}`} reloadDocument onClick={forgetRequest}>
          Start over
        </Link>
      </div>
    </main>
  );
}
