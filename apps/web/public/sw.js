// Director's service worker (plans/notifications.md): shows each push, since Safari takes the
// permission away from a site whose push shows nothing, and opens its chat when it's tapped. It
// handles no fetches. Plain JavaScript, served as it is.

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

/** A path on this origin, else the app's root. */
function samePath(url) {
  if (typeof url !== "string") return "/";
  const parsed = new URL(url, self.location.origin);
  return parsed.origin === self.location.origin ? parsed.pathname + parsed.search : "/";
}

self.addEventListener("push", (event) => {
  let message = {};
  try {
    message = event.data ? event.data.json() : {};
  } catch {
    message = {};
  }
  const url = samePath(message.url);
  const shown = self.registration.showNotification(
    typeof message.title === "string" && message.title !== "" ? message.title : "Director",
    {
      body: typeof message.body === "string" ? message.body : "",
      icon: "/icon-192.png",
      // A newer one about the same chat takes the older one's place.
      tag: url,
      data: { url },
    },
  );
  let badge = Promise.resolve();
  if (typeof message.count === "number" && "setAppBadge" in navigator) {
    badge = (message.count > 0 ? navigator.setAppBadge(message.count) : navigator.clearAppBadge()).catch(() => {});
  }
  event.waitUntil(Promise.all([shown, badge]));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const url = samePath(event.notification.data && event.notification.data.url);
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      const open = windows.find((client) => new URL(client.url).origin === self.location.origin);
      if (open === undefined) {
        await self.clients.openWindow(url);
        return;
      }
      // The page moves to the chat itself, without a reload (`useOpenFromNotifications`).
      open.postMessage({ type: "open", url });
      await open.focus();
    })(),
  );
});

// A push service that ended a subscription (Firefox does): subscribe again with the same key,
// and tell the server.
self.addEventListener("pushsubscriptionchange", (event) => {
  event.waitUntil(
    (async () => {
      const key = event.oldSubscription && event.oldSubscription.options.applicationServerKey;
      if (!key) return;
      const subscription = await self.registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
      const { endpoint, keys } = subscription.toJSON();
      await fetch("/api/notifications/devices", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ endpoint, p256dh: keys.p256dh, auth: keys.auth }),
      });
    })(),
  );
});
