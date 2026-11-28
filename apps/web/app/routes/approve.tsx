import { useEffect, useState } from "react";
import { useNavigate } from "react-router";
import { api, json } from "../api";
import type { ApprovedLink } from "../bindings/ApprovedLink";
import type { ApproveLink } from "../bindings/ApproveLink";
import type { LinkedRequest } from "../bindings/LinkedRequest";
import type { LookLink } from "../bindings/LookLink";
import { errorText } from "../load";
import type { Route } from "./+types/approve";

/**
 * A sign-in email's link, `/approve#<token>` (`plans/sign-in-anywhere.md`, piece 5): the device
 * asking, then its number among three. In the browser that asked, one button signs it in. The
 * token stays in the fragment, which browsers never send, and reaches the daemon only in request
 * bodies.
 */
export function clientLoader() {
  return { token: window.location.hash.slice(1) };
}

export default function ApprovePage({ loaderData }: Route.ComponentProps) {
  const { token } = loaderData;
  const navigate = useNavigate();
  const [request, setRequest] = useState<LinkedRequest | null>(null);
  const [said, setSaid] = useState<string | null>(token === "" ? "This link is cut short; open the whole link." : null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (token === "") return;
    const input: LookLink = { token };
    api<LinkedRequest>("/auth/approve/look", json("POST", input)).then(setRequest, (cause: unknown) =>
      setSaid(errorText(cause)),
    );
  }, [token]);

  /** `number`: the one picked; none in the browser that asked; 0, not among them, ends it. */
  async function answer(number: number | null) {
    setBusy(true);
    try {
      const input: ApproveLink = { token, number };
      const approved = await api<ApprovedLink>("/auth/approve", json("POST", input));
      if (approved.signed_in) {
        void navigate("/");
        return;
      }
      setSaid("Approved. That screen signs in now.");
    } catch (cause) {
      setSaid(number === 0 ? "Ended. If that wasn't you, change your password." : errorText(cause));
    }
    setRequest(null);
    setBusy(false);
  }

  return (
    <main className="auth">
      <div className="card">
        <h1>Sign in to Director</h1>
        {said !== null && <p role="status">{said}</p>}
        {request !== null && (
          <>
            <p>
              Sign in on {request.device ?? "a device"}?
              {request.address !== null && <span className="muted small"> From {request.address}.</span>}
            </p>
            {request.same_browser ? (
              <button type="button" className="primary" disabled={busy} onClick={() => void answer(null)}>
                Sign in here
              </button>
            ) : (
              <>
                <p className="muted small">Pick the number that screen shows.</p>
                <div className="row">
                  {request.numbers.map((number) => (
                    <button
                      key={number}
                      type="button"
                      className="primary"
                      disabled={busy}
                      onClick={() => void answer(number)}
                    >
                      {number}
                    </button>
                  ))}
                </div>
                <button type="button" disabled={busy} onClick={() => void answer(0)}>
                  My number isn't here
                </button>
              </>
            )}
          </>
        )}
      </div>
    </main>
  );
}
