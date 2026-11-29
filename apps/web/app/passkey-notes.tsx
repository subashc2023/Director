import { useState } from "react";
import { api, json } from "./api";
import type { AddingPasskey } from "./bindings/AddingPasskey";
import type { AddPasskey } from "./bindings/AddPasskey";
import type { FinishPasskey } from "./bindings/FinishPasskey";
import type { PasskeyInfo } from "./bindings/PasskeyInfo";
import { useLoad } from "./load";
import { aaguidOf, createPasskey, isAlreadyThere, madeOnPhone } from "./passkey";
import { deviceKind } from "./passkey-help";
import { usePage } from "./shell-state";

/**
 * Under an empty draft, what a sign-in without a passkey here leaves to do
 * (`plans/sign-in-anywhere.md`, The rules). A limited login is offered Add a passkey here; once
 * one waits, it says to keep it from a signed-in device. A full login is told of a passkey that
 * waits, and Review opens Settings → Security, where Keep and Remove are.
 */
export function PasskeyNotes() {
  const { limited, setSettings } = usePage();
  const [passkeys, reload] = useLoad<PasskeyInfo[]>("/me/passkeys");
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);
  if (passkeys.status !== "ready") return null;
  const waiting = passkeys.data.filter((passkey) => passkey.waiting);

  async function addHere() {
    setBusy(true);
    setSaid(null);
    try {
      const start: AddPasskey = { password: null };
      const adding = await api<AddingPasskey>("/me/passkeys", json("POST", start));
      const credential = await createPasskey(adding.options);
      const finish: FinishPasskey = {
        registration: adding.registration,
        name: deviceKind(navigator.userAgent, navigator.maxTouchPoints) === "computer" ? "Computer" : "Phone",
        credential,
        aaguid: aaguidOf(credential),
        on_phone: madeOnPhone(credential),
      };
      await api<PasskeyInfo>("/me/passkeys/finish", json("POST", finish));
      setSaid("Added. Keep it from a signed-in device.");
      reload();
    } catch (cause) {
      if (isAlreadyThere(cause)) setSaid("This device has one already.");
      // The password is due by now: Settings asks for it.
      else if (!(cause instanceof DOMException)) setSettings("security");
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
  if (limited && waiting.length > 0) {
    return (
      <p className="first-run muted" role="status">
        Passkey waiting: keep it from a signed-in device.
      </p>
    );
  }
  if (limited) {
    return (
      <ul className="first-run" aria-label="Passkey">
        <li className="muted">Signed in for a day</li>
        <li>
          <button type="button" className="link" disabled={busy} onClick={() => void addHere()}>
            Add a passkey here
          </button>
        </li>
      </ul>
    );
  }
  if (waiting.length > 0) {
    return (
      <ul className="first-run" aria-label="New passkey">
        <li className="muted">New passkey waiting</li>
        <li>
          <button type="button" className="link" onClick={() => setSettings("security")}>
            Review
          </button>
        </li>
      </ul>
    );
  }
  return null;
}
