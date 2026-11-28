import type { NewPushDevice } from "./bindings/NewPushDevice";

// Notifications on this device (`plans/notifications.md`): whether it can get them, and turning
// them on and off through the browser's Push API and Director's service worker (`public/sw.js`).

/** Where this device stands: what Settings shows beside its button. */
export type DeviceState = "unsupported" | "home-screen" | "blocked" | "off" | "on";

export const DEVICE_STATE_TEXT: Record<DeviceState, string> = {
  unsupported: "Not supported here",
  "home-screen": "Add to Home Screen first",
  blocked: "Blocked in browser settings",
  off: "Off",
  on: "On",
};

/** What a device can do, as `deviceState` reads it. */
export interface PushEnvironment {
  /** The browser has service workers, the Push API and notifications. */
  push: boolean;
  /** An iPhone or iPad, where a page in Safari gets no pushes until it's on the Home Screen. */
  apple: boolean;
  /** Opened from the Home Screen, as an app. */
  standalone: boolean;
  permission: NotificationPermission | null;
  /** This browser has a subscription the server knows. */
  subscribed: boolean;
}

export function deviceState(env: PushEnvironment): DeviceState {
  if (!env.push) return env.apple && !env.standalone ? "home-screen" : "unsupported";
  if (env.permission === "denied") return "blocked";
  return env.subscribed ? "on" : "off";
}

/** The bytes of a base64url string, as `applicationServerKey` takes them. */
export function base64urlBytes(text: string): Uint8Array<ArrayBuffer> {
  const base64 = text
    .replace(/-/g, "+")
    .replace(/_/g, "/")
    .padEnd(Math.ceil(text.length / 4) * 4, "=");
  return Uint8Array.from(atob(base64), (char) => char.charCodeAt(0));
}

/** Whether a subscription's key is `key`. */
export function sameBytes(subscribed: ArrayBuffer | null, key: Uint8Array): boolean {
  if (subscribed === null || subscribed.byteLength !== key.length) return false;
  const bytes = new Uint8Array(subscribed);
  return bytes.every((byte, at) => byte === key[at]);
}

/** This browser's environment, read now. */
export function pushEnvironment(subscribed: boolean): PushEnvironment {
  const push = "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
  const apple =
    /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
  const standalone =
    window.matchMedia("(display-mode: standalone)").matches ||
    ("standalone" in navigator && navigator.standalone === true);
  return { push, apple, standalone, permission: "Notification" in window ? Notification.permission : null, subscribed };
}

/** This browser's push subscription, if it has one. */
export async function currentSubscription(): Promise<PushSubscription | null> {
  if (!("serviceWorker" in navigator)) return null;
  const registration = await navigator.serviceWorker.getRegistration("/");
  return (await registration?.pushManager.getSubscription()) ?? null;
}

/**
 * Asks the browser (from the user's tap, as iOS requires) and subscribes with the server's
 * `key`, through Director's service worker. Null when the user said no.
 */
export async function subscribe(key: string): Promise<NewPushDevice | null> {
  if ((await Notification.requestPermission()) !== "granted") return null;
  const registration = await navigator.serviceWorker.register("/sw.js", { scope: "/" });
  await navigator.serviceWorker.ready;
  const applicationServerKey = base64urlBytes(key);
  let subscription = await registration.pushManager.getSubscription();
  // One made under a key the server no longer has would be refused by its push service.
  if (subscription !== null && !sameBytes(subscription.options.applicationServerKey, applicationServerKey)) {
    await subscription.unsubscribe();
    subscription = null;
  }
  subscription ??= await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey });
  const { endpoint, keys } = subscription.toJSON();
  if (endpoint === undefined || keys?.p256dh === undefined || keys.auth === undefined) {
    throw new Error("The browser's subscription has no keys");
  }
  return { endpoint, p256dh: keys.p256dh, auth: keys.auth };
}

/** Ends this browser's subscription, if it has one. */
export async function unsubscribe(): Promise<void> {
  await (await currentSubscription())?.unsubscribe();
}
