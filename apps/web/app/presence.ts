import { useEffect } from "react";
import type { PresenceBeat } from "./bindings/PresenceBeat";

// Telling the server you're here, so nothing buzzes while you use Director
// (`plans/notifications.md`, Away): a beat every 30 seconds while the tab is visible and used,
// and a word when it hides.

export const BEAT_MS = 30_000;
/** A visible tab untouched for this long doesn't count: you may have walked away. */
export const USED_WITHIN_MS = 5 * 60_000;

/** Whether a tab counts as you being here. */
export function isHere(visible: boolean, lastUsed: number, now: number): boolean {
  return visible && now - lastUsed < USED_WITHIN_MS;
}

/** Sends this tab's beats while the shell is open. */
export function usePresence() {
  useEffect(() => {
    const tab = crypto.randomUUID();
    let lastUsed = Date.now();
    const send = (here: boolean) => {
      const beat: PresenceBeat = { tab, here };
      // `keepalive`: the word that the tab hid still goes as the page closes.
      fetch("/api/presence", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(beat),
        keepalive: true,
      }).catch(() => {});
    };
    const visible = () => document.visibilityState === "visible";
    const tick = () => {
      if (isHere(visible(), lastUsed, Date.now())) send(true);
    };
    const used = () => {
      const was = isHere(visible(), lastUsed, Date.now());
      lastUsed = Date.now();
      if (!was) send(true);
    };
    // Shown again, it says so at once: hiding told the server it was leaving.
    const shown = () => {
      if (!visible()) return send(false);
      lastUsed = Date.now();
      send(true);
    };
    const hidden = () => send(false);
    const touches = ["pointerdown", "keydown", "wheel"] as const;
    for (const name of touches) window.addEventListener(name, used, { passive: true });
    document.addEventListener("visibilitychange", shown);
    window.addEventListener("pagehide", hidden);
    tick();
    const timer = window.setInterval(tick, BEAT_MS);
    return () => {
      window.clearInterval(timer);
      for (const name of touches) window.removeEventListener(name, used);
      document.removeEventListener("visibilitychange", shown);
      window.removeEventListener("pagehide", hidden);
      send(false);
    };
  }, []);
}
