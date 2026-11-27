import { useEffect, useId, useRef, useState } from "react";
import { api, json } from "./api";
import type { ApproveSignIn } from "./bindings/ApproveSignIn";
import type { PasskeyCheck } from "./bindings/PasskeyCheck";
import type { SignInRequest } from "./bindings/SignInRequest";
import { errorText } from "./load";
import { getPasskey } from "./passkey";

/**
 * On a full login, the account's sign-ins waiting for approval (`plans/sign-in-anywhere.md`,
 * piece 4), from `/api/me/events`: the oldest shows in a dialog with three numbers, My number
 * isn't here, and Deny. The right number asks this device for a passkey tap, and the waiting
 * device is in. A limited login gets no stream (403), and the browser stops asking.
 */
export function SignInRequests({ limited }: { limited: boolean }) {
  const [waiting, setWaiting] = useState<SignInRequest[]>([]);
  useEffect(() => {
    if (limited) return;
    let source: EventSource | null = null;
    let closed = false;
    const open = () => {
      source = new EventSource("/api/me/events");
      source.addEventListener("signin_requests", (event) => {
        setWaiting(JSON.parse((event as MessageEvent<string>).data) as SignInRequest[]);
      });
      // The stream lasts 15 minutes, then says to open it again.
      source.addEventListener("renew", () => {
        source?.close();
        if (!closed) open();
      });
    };
    open();
    return () => {
      closed = true;
      source?.close();
    };
  }, [limited]);
  const first = waiting[0];
  if (first === undefined) return null;
  return <Approve key={first.id} request={first} onDone={() => setWaiting((now) => now.filter((r) => r.id !== first.id))} />;
}

function Approve({ request, onDone }: { request: SignInRequest; onDone: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const id = useId();
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element !== null && !element.open) element.showModal();
  }, []);
  const path = `/me/signin-requests/${encodeURIComponent(request.id)}`;

  async function pick(number: number) {
    setBusy(true);
    setSaid(null);
    try {
      const check = await api<PasskeyCheck>("/me/passkey-check", { method: "POST" });
      const credential = await getPasskey(check.options);
      const input: ApproveSignIn = { number, check: check.check, credential };
      await api<void>(`${path}/approve`, json("POST", input));
      close();
    } catch (cause) {
      setSaid(cause instanceof DOMException ? "No passkey: not approved." : errorText(cause));
      setBusy(false);
    }
  }

  async function deny() {
    setBusy(true);
    try {
      await api<void>(`${path}/deny`, { method: "POST" });
    } catch {
      // Gone already: nothing left to deny.
    }
    close();
  }

  function close() {
    if (dialog.current?.open) dialog.current.close();
    onDone();
  }

  const device = request.device ?? "a device";
  return (
    <dialog ref={dialog} className="ask" role="alertdialog" aria-labelledby={id} onCancel={(event) => event.preventDefault()}>
      <h2 id={id}>Sign in on {device}?</h2>
      <p className="muted small">
        {request.address !== null && `From ${request.address}. `}Pick the number it shows.
      </p>
      <div className="ask-actions">
        {request.numbers.map((number) => (
          <button key={number} type="button" className="primary" disabled={busy} onClick={() => void pick(number)}>
            {number}
          </button>
        ))}
      </div>
      {said !== null && (
        <p role="alert" className="error">
          {said}
        </p>
      )}
      <div className="ask-actions">
        <button type="button" disabled={busy} onClick={() => void deny()}>
          My number isn't here
        </button>
        <button type="button" className="danger" disabled={busy} onClick={() => void deny()}>
          Deny
        </button>
      </div>
    </dialog>
  );
}
