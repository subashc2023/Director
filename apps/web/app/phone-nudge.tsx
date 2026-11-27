import { useState } from "react";
import { api, json } from "./api";
import type { AddingPasskey } from "./bindings/AddingPasskey";
import type { AddPasskey } from "./bindings/AddPasskey";
import type { FinishPasskey } from "./bindings/FinishPasskey";
import type { PasskeyInfo } from "./bindings/PasskeyInfo";
import { useLoad } from "./load";
import { aaguidOf, createPasskey, isAlreadyThere, madeOnPhone } from "./passkey";
import { deviceKind } from "./passkey-help";
import { useShell } from "./shell-state";

/** Where Not now is kept, on this computer. */
const HIDDEN = "director.phoneNudge";

function hidden(): boolean {
  try {
    return localStorage.getItem(HIDDEN) === "hidden";
  } catch {
    return false;
  }
}

function hide() {
  try {
    localStorage.setItem(HIDDEN, "hidden");
  } catch {
    // Storage blocked: it shows again next time.
  }
}

/**
 * Under an empty draft on a computer, while none of the account's passkeys has been on a phone:
 * Add a phone, before you're away from the computer and need it (`plans/sign-in-anywhere.md`,
 * piece 3). It adds the passkey right here when the login is new enough to skip the password, and
 * otherwise opens Settings → Account, which asks for it.
 */
export function PhoneNudge() {
  const { limited, setSettings } = useShell();
  const [passkeys, reload] = useLoad<PasskeyInfo[]>("/me/passkeys");
  const [closed, setClosed] = useState(hidden);
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);
  if (closed || limited || deviceKind(navigator.userAgent, navigator.maxTouchPoints) !== "computer") return null;
  if (passkeys.status !== "ready" || passkeys.data.length === 0) return null;
  if (said === null && passkeys.data.some((passkey) => passkey.on_phone)) return null;

  async function addPhone() {
    setBusy(true);
    setSaid(null);
    try {
      const start: AddPasskey = { password: null };
      const adding = await api<AddingPasskey>("/me/passkeys", json("POST", start));
      const credential = await createPasskey(adding.options, { phone: true });
      const finish: FinishPasskey = {
        registration: adding.registration,
        name: "Phone",
        credential,
        aaguid: aaguidOf(credential),
        on_phone: madeOnPhone(credential),
      };
      await api<PasskeyInfo>("/me/passkeys/finish", json("POST", finish));
      setSaid("Added. Your phone can sign in.");
      reload();
    } catch (cause) {
      if (isAlreadyThere(cause)) {
        hide();
        setSaid("Your phone is ready.");
      } else if (!(cause instanceof DOMException && cause.name === "NotAllowedError")) {
        // The password is due, or this page isn't at the passkeys' domain: Settings says which.
        setSettings("account");
      }
    } finally {
      setBusy(false);
    }
  }

  if (said !== null) {
    return (
      <p className="first-run" role="status">
        {said}
      </p>
    );
  }
  return (
    <ul className="first-run" aria-label="Phone">
      <li className="muted">Phone not set up</li>
      <li>
        <button type="button" className="link" disabled={busy} onClick={() => void addPhone()}>
          Add a phone
        </button>
      </li>
      <li>
        <button
          type="button"
          className="link"
          onClick={() => {
            hide();
            setClosed(true);
          }}
        >
          Not now
        </button>
      </li>
    </ul>
  );
}
