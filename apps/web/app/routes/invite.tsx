import { useState, type FormEvent } from "react";
import { Link, useNavigate, useRevalidator } from "react-router";
import { ApiError, api, json } from "../api";
import { PASSWORD } from "../auth";
import type { AuthState } from "../bindings/AuthState";
import type { InvitePreview } from "../bindings/InvitePreview";
import type { InviteToken } from "../bindings/InviteToken";
import type { Org } from "../bindings/Org";
import type { SignIn } from "../bindings/SignIn";
import type { SignInAnswer } from "../bindings/SignInAnswer";
import type { SignInPasskey } from "../bindings/SignInPasskey";
import type { SignUp } from "../bindings/SignUp";
import type { User } from "../bindings/User";
import { errorText } from "../load";
import { getPasskey } from "../passkey";
import { formatDateTime } from "../format";
import type { Route } from "./+types/invite";

/**
 * An invite link, `/invite#<token>`: what the invite offers, then joining, after signing in or
 * up when nobody is signed in here. The token stays in the fragment, which browsers never send,
 * and reaches the daemon only in request bodies.
 */
export async function clientLoader() {
  const token = window.location.hash.slice(1);
  const auth = await api<AuthState>("/auth");
  if (token === "") {
    return { token, auth, preview: null, problem: "This link has no invite in it; ask for the whole link." };
  }
  try {
    const input: InviteToken = { token };
    const preview = await api<InvitePreview>("/invites/lookup", json("POST", input));
    return { token, auth, preview, problem: null };
  } catch (cause) {
    if (cause instanceof ApiError && cause.status === 404) {
      return { token, auth, preview: null, problem: cause.message };
    }
    throw cause;
  }
}

const ROLE_WORD = { owner: "an owner", admin: "an admin", member: "a member" } as const;

type PasskeyAttempt = Omit<Extract<SignInAnswer, { step: "passkey" }>, "step">;

function text(form: FormData, name: string): string {
  const value = form.get(name);
  return typeof value === "string" ? value : "";
}

export default function InvitePage({ loaderData }: Route.ComponentProps) {
  const { token, auth, preview, problem } = loaderData;
  const navigate = useNavigate();
  const { revalidate } = useRevalidator();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Signed in on this page, so the account exists even if joining then failed. */
  const [signedIn, setSignedIn] = useState(false);
  /** The password was right, and the account's passkey is next (as on the sign-in page). */
  const [passkey, setPasskey] = useState<PasskeyAttempt | null>(null);

  async function attempt(run: () => Promise<void>) {
    setPending(true);
    setError(null);
    try {
      await run();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }

  async function join() {
    const input: InviteToken = { token };
    await api<Org>("/invites/accept", json("POST", input));
    void navigate("/chat");
  }

  function signIn(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    void attempt(async () => {
      const input: SignIn = { email: text(form, "email"), password: text(form, "password") };
      const answer = await api<SignInAnswer>("/auth/signin", json("POST", input));
      if (answer.step === "passkey") {
        setPasskey({ attempt: answer.attempt, options: answer.options, providers: answer.providers });
        return;
      }
      setSignedIn(true);
      await join();
    });
  }

  /** A button, since Safari asks the authenticator only after a tap. */
  function signInWithPasskey(step: PasskeyAttempt) {
    void attempt(async () => {
      try {
        const credential = await getPasskey(step.options);
        const input: SignInPasskey = { attempt: step.attempt, credential };
        await api<User>("/auth/signin/passkey", json("POST", input));
      } catch (cause) {
        // An attempt works once, so the next try starts from the password.
        setPasskey(null);
        throw cause;
      }
      setSignedIn(true);
      await join();
    });
  }

  function signUp(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const password = text(form, "password");
    if (password !== text(form, "confirm")) {
      setError("The two passwords differ.");
      return;
    }
    void attempt(async () => {
      const input: SignUp = { name: text(form, "name"), email: text(form, "email"), password, invite: token };
      await api<User>("/auth/signup", json("POST", input));
      void navigate("/chat");
    });
  }

  function signOut() {
    void attempt(async () => {
      await api<void>("/auth/signout", { method: "POST" });
      await revalidate();
    });
  }

  const user = auth.user;
  return (
    <main className="auth">
      <div className="card invite">
        <h1>{preview === null ? "Invite" : `Join ${preview.org}`}</h1>
        {problem !== null && (
          <p role="alert" className="error">
            {problem}
          </p>
        )}
        {preview !== null && (
          <p>
            {preview.invited_by} invited you to {preview.org} as {ROLE_WORD[preview.role]}
            {preview.teams.length > 0 && `, in ${preview.teams.join(", ")}`}. The link works once, until{" "}
            {formatDateTime(preview.expires_at)}.
          </p>
        )}
        {preview !== null && user !== null && (
          <>
            <p className="muted">
              Signed in as {user.name} ({user.email}).
            </p>
            <button type="button" className="primary" disabled={pending} onClick={() => void attempt(join)}>
              Join {preview.org}
            </button>
            <button type="button" className="link" disabled={pending} onClick={signOut}>
              Not you? Sign out
            </button>
          </>
        )}
        {preview !== null && user === null && !signedIn && passkey !== null && (
          <>
            <p className="muted">Your password is right. Now your passkey.</p>
            <button
              type="button"
              className="primary"
              disabled={pending}
              autoFocus
              onClick={() => signInWithPasskey(passkey)}
            >
              {pending ? "Waiting for your passkey…" : "Continue with passkey"}
            </button>
          </>
        )}
        {preview !== null && user === null && !signedIn && passkey === null && (
          <>
            <form className="stack" onSubmit={signUp}>
              <h2>New to Director</h2>
              <label>
                Name
                <input name="name" autoComplete="name" required />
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
              <button type="submit" className="primary" disabled={pending}>
                Create account and join
              </button>
            </form>
            <form className="stack" onSubmit={signIn}>
              <h2>Have an account here</h2>
              <label>
                Email
                <input name="email" type="email" autoComplete="username" required />
              </label>
              <label>
                Password
                <input name="password" type="password" autoComplete="current-password" required />
              </label>
              <button type="submit" disabled={pending}>
                Sign in and join
              </button>
            </form>
          </>
        )}
        {error !== null && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        {(user !== null || signedIn) && <Link to="/chat">Go to your chats</Link>}
        {user === null && !signedIn && preview === null && <Link to="/signin">Sign in</Link>}
      </div>
    </main>
  );
}
