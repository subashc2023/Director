import { useEffect, useState } from "react";
import { api, json } from "./api";
import type { Notifications } from "./bindings/Notifications";
import type { NotificationsPatch } from "./bindings/NotificationsPatch";
import type { PushDevice } from "./bindings/PushDevice";
import { formatDateTime } from "./format";
import { errorText, Loaded, useLoad } from "./load";
import {
  currentSubscription,
  DEVICE_STATE_TEXT,
  deviceState,
  pushEnvironment,
  subscribe,
  unsubscribe,
} from "./notifications";
import { Switch } from "./switch";

/** Settings → Notifications (`plans/notifications.md`): this device, the account's devices, and what sends one. */
export function NotificationSettings() {
  const [settings, reload] = useLoad<Notifications>("/notifications");
  if (settings.status !== "ready") return <Loaded what="notifications" state={settings} retry={reload} />;
  return (
    <>
      <p className="muted small">When an agent needs you and you're away.</p>
      <section>
        <h3>This device</h3>
        <ThisDevice settings={settings.data} onChange={reload} />
      </section>
      <section>
        <h3>Devices</h3>
        <Devices devices={settings.data.devices} onChange={reload} />
      </section>
      <section>
        <h3>Options</h3>
        <Choices settings={settings.data} onChange={reload} />
      </section>
    </>
  );
}

/** Turning notifications on or off here, and a test. */
function ThisDevice({ settings, onChange }: { settings: Notifications; onChange: () => void }) {
  const here = settings.devices.find((device) => device.this_device);
  // Whether this browser holds a subscription, read once the server's list is in.
  const [subscribed, setSubscribed] = useState<boolean | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState(false);
  useEffect(() => {
    let cancelled = false;
    currentSubscription().then(
      (subscription) => !cancelled && setSubscribed(subscription !== null),
      () => !cancelled && setSubscribed(false),
    );
    return () => {
      cancelled = true;
    };
  }, [settings]);
  if (subscribed === null) return null;
  const state = deviceState(pushEnvironment(subscribed && here !== undefined));

  async function act(action: () => Promise<void>) {
    setPending(true);
    setError(null);
    setSent(false);
    try {
      await action();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }
  const turnOn = () =>
    act(async () => {
      const device = await subscribe(settings.key);
      if (device !== null) await api<PushDevice>("/notifications/devices", json("POST", device));
      onChange();
    });
  const turnOff = () =>
    act(async () => {
      if (here !== undefined) await api<void>(`/notifications/devices/${here.id}`, { method: "DELETE" });
      await unsubscribe();
      onChange();
    });
  const test = () =>
    act(async () => {
      await api<void>("/notifications/test", { method: "POST" });
      setSent(true);
    });

  return (
    <div className="stack">
      <div className="row">
        <span>{DEVICE_STATE_TEXT[state]}</span>
        {state === "off" && (
          <button type="button" onClick={() => void turnOn()} disabled={pending}>
            Turn on
          </button>
        )}
        {state === "on" && (
          <>
            <button type="button" onClick={() => void test()} disabled={pending}>
              Send a test
            </button>
            <button type="button" onClick={() => void turnOff()} disabled={pending}>
              Turn off
            </button>
          </>
        )}
        {sent && <span role="status">Sent.</span>}
      </div>
      {state === "home-screen" && (
        <p className="muted small">In Safari, Share, then Add to Home Screen. Open Director from there.</p>
      )}
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </div>
  );
}

function Devices({ devices, onChange }: { devices: PushDevice[]; onChange: () => void }) {
  if (devices.length === 0) return <p className="muted small">None yet.</p>;
  return (
    <div className="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Device</th>
            <th>
              <span className="visually-hidden">Remove</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {devices.map((device) => (
            <DeviceRow key={device.id} device={device} onRemoved={onChange} />
          ))}
        </tbody>
      </table>
    </div>
  );
}

function DeviceRow({ device, onRemoved }: { device: PushDevice; onRemoved: () => void }) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function remove() {
    setPending(true);
    setError(null);
    try {
      await api<void>(`/notifications/devices/${device.id}`, { method: "DELETE" });
      if (device.this_device) await unsubscribe();
      onRemoved();
    } catch (cause) {
      setError(errorText(cause));
      setPending(false);
    }
  }
  return (
    <tr>
      <td>
        {device.device !== null || device.user_agent !== null ? (
          <span title={device.user_agent ?? undefined}>{device.device ?? device.user_agent}</span>
        ) : (
          <span className="muted">Unknown device</span>
        )}
        {device.this_device && <span className="tag">this device</span>}
        <div className="muted small">Added {formatDateTime(device.created_at)}</div>
      </td>
      <td>
        <button type="button" onClick={() => void remove()} disabled={pending}>
          Remove
        </button>
        {error !== null && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </td>
    </tr>
  );
}

/** Finished work, and email when the server sends mail. */
function Choices({ settings, onChange }: { settings: Notifications; onChange: () => void }) {
  const [error, setError] = useState<string | null>(null);
  async function set(patch: NotificationsPatch) {
    setError(null);
    try {
      await api<void>("/notifications", json("PATCH", patch));
      onChange();
    } catch (cause) {
      setError(errorText(cause));
    }
  }
  return (
    <div className="stack">
      <Switch checked={settings.finished} onChange={(finished) => void set({ finished })}>
        Finished work
      </Switch>
      <p className="muted small">When a chat you started is done.</p>
      {settings.email !== null && (
        <>
          <Switch checked={settings.email} onChange={(email) => void set({ email })}>
            Email me too
          </Switch>
          <p className="muted small">At most one an hour for each chat.</p>
        </>
      )}
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </div>
  );
}
