import { useState } from "react";
import type { PasskeyInfo } from "./bindings/PasskeyInfo";
import { useLoad } from "./load";
import { deviceKind } from "./passkey-help";
import { usePage } from "./shell-state";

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
 * piece 3). It opens Settings → Security, whose Add a phone takes the password and goes straight
 * to the browser's phone sheet.
 */
export function PhoneNudge() {
  const { limited, setSettings } = usePage();
  const [passkeys] = useLoad<PasskeyInfo[]>("/me/passkeys");
  const [closed, setClosed] = useState(hidden);
  if (closed || limited || deviceKind(navigator.userAgent, navigator.maxTouchPoints) !== "computer") return null;
  if (passkeys.status !== "ready" || passkeys.data.length === 0) return null;
  if (passkeys.data.some((passkey) => passkey.on_phone)) return null;
  return (
    <ul className="first-run" aria-label="Phone">
      <li className="muted">Phone not set up</li>
      <li>
        <button type="button" className="link" onClick={() => setSettings("security")}>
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
