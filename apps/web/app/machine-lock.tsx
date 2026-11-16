import { Lock, LockOpen } from "lucide-react";
import { useState } from "react";
import { api, json } from "./api";
import type { LockState } from "./bindings/LockState";
import type { Machine } from "./bindings/Machine";
import type { UnlockMachine } from "./bindings/UnlockMachine";
import type { Unlocking } from "./bindings/Unlocking";
import { errorText } from "./load";
import { getPasskey } from "./passkey";

/**
 * Unlocks machine `id` with one of the account's passkeys: the machine issues a challenge, the
 * user's authenticator signs it, and the machine checks the answer against the passkeys it
 * pinned. Resolves with its lock then; throws the server's or the browser's error.
 */
export async function unlockMachine(id: number): Promise<LockState> {
  const unlocking = await api<Unlocking>(`/machines/${id}/unlock`, { method: "POST" });
  const credential = await getPasskey(unlocking.options);
  const finish: UnlockMachine = { challenge: unlocking.challenge, credential };
  return api<LockState>(`/machines/${id}/unlock/finish`, json("POST", finish));
}

/** "11 h 59 m left", for an unlock's window. */
export function timeLeft(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return hours > 0 ? `${hours} h ${minutes} m left` : `${Math.max(minutes, 1)} m left`;
}

/** Unlock for a locked machine, or Lock now for an unlocked one; nothing for one without a lock. */
export function LockButton({
  machine,
  className,
  onChange,
}: {
  machine: Machine;
  className?: string;
  onChange: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const state = machine.lock.state;
  if (state === "off") return null;
  async function act() {
    setBusy(true);
    setError(null);
    try {
      if (state === "locked") await unlockMachine(machine.id);
      else await api<LockState>(`/machines/${machine.id}/lock`, { method: "POST" });
      onChange();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <button type="button" className={className} onClick={() => void act()} disabled={busy}>
        {state === "locked" ? <LockOpen size={14} aria-hidden="true" /> : <Lock size={14} aria-hidden="true" />}
        {state === "locked" ? (busy ? "Unlocking…" : "Unlock") : busy ? "Locking…" : "Lock now"}
      </button>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </>
  );
}
