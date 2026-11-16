import { Form, redirect, useNavigation } from "react-router";
import { api, json } from "../api";
import { formText, PASSWORD, refusal } from "../auth";
import type { ResetPassword } from "../bindings/ResetPassword";
import type { User } from "../bindings/User";
import type { Route } from "./+types/reset";

/**
 * A reset link from the server's owner, `/reset#<token>`: a new password, which signs this
 * browser in and every other one out, and removes the account's passkeys. The token stays in the
 * fragment, which browsers never send, and reaches the daemon only in the request body.
 */
export function clientLoader() {
  return { token: window.location.hash.slice(1) };
}

export async function clientAction({ request }: Route.ClientActionArgs) {
  const form = await request.formData();
  const password = formText(form, "password");
  if (password !== formText(form, "confirm")) return { error: "The two passwords differ." };
  const input: ResetPassword = { token: formText(form, "token"), password };
  try {
    await api<User>("/auth/reset", json("POST", input));
  } catch (cause) {
    return { error: refusal(cause) };
  }
  return redirect("/chat");
}

export default function ResetPage({ loaderData, actionData }: Route.ComponentProps) {
  const busy = useNavigation().state !== "idle";
  const { token } = loaderData;
  return (
    <main className="auth">
      <Form method="post" className="card">
        <h1>Set a new password</h1>
        {token === "" ? (
          <p role="alert" className="error">
            This link has no reset in it; ask for the whole link.
          </p>
        ) : (
          <>
            <p className="muted">Signs out every other device, and removes the account's passkeys.</p>
            <input type="hidden" name="token" value={token} />
            <label>
              New password
              <input
                name="password"
                type="password"
                autoComplete="new-password"
                required
                autoFocus
                minLength={PASSWORD.min}
                maxLength={PASSWORD.max}
              />
              <small className="muted">At least {PASSWORD.min} characters.</small>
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
              {busy ? "Saving…" : "Set password"}
            </button>
          </>
        )}
      </Form>
    </main>
  );
}
