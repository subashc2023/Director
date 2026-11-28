import { Lock, LockOpen } from "lucide-react";
import { api, json } from "./api";
import type { LockState } from "./bindings/LockState";
import type { Machine } from "./bindings/Machine";
import type { UnlockMachine } from "./bindings/UnlockMachine";
import type { Unlocking } from "./bindings/Unlocking";
import { useAction } from "./load";
import { getPasskey } from "./passkey";
import { ICON_SIZE } from "./icons";

/**
 * Unlocks machine `id` with one of the account's passkeys: the machine issues a challenge, the
 * user's authenticator signs it, and the machine checks the answer against the passkeys it
 * pinned. Resolves with its lock then; throws the server's or the browser's error.
 */
async function unlockMachine(id: number): Promise<LockState> {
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
  const { pending: busy, error, run } = useAction(onChange);
  const state = machine.lock.state;
  if (state === "off") return null;
  function act() {
    void run(() =>
      state === "locked"
        ? unlockMachine(machine.id)
        : api<LockState>(`/machines/${machine.id}/lock`, { method: "POST" }),
    );
  }
  return (
    <>
      <button type="button" className={className} onClick={act} disabled={busy}>
        {state === "locked" ? (
          <LockOpen size={ICON_SIZE.inline} aria-hidden="true" />
        ) : (
          <Lock size={ICON_SIZE.inline} aria-hidden="true" />
        )}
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
