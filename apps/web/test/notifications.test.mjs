// Guards which state Settings shows for this device, the key's decoding, and when a tab counts as here.
import assert from "node:assert/strict";
import { test } from "node:test";
import { base64urlBytes, DEVICE_STATE_TEXT, deviceState, sameBytes } from "../app/notifications.ts";
import { isHere, USED_WITHIN_MS } from "../app/presence.ts";

const base = { push: true, apple: false, standalone: false, permission: "default", subscribed: false };

test("a device's state: unsupported, Home Screen first on an iPhone's Safari, blocked, off or on", () => {
  const state = (env) => DEVICE_STATE_TEXT[deviceState({ ...base, ...env })];
  assert.equal(state({ push: false }), "Not supported here");
  assert.equal(state({ push: false, apple: true }), "Add to Home Screen first");
  // On the Home Screen, an iPhone without push is too old.
  assert.equal(state({ push: false, apple: true, standalone: true }), "Not supported here");
  assert.equal(state({ permission: "denied" }), "Blocked in browser settings");
  assert.equal(state({ permission: "denied", subscribed: true }), "Blocked in browser settings");
  assert.equal(state({}), "Off");
  assert.equal(state({ permission: "granted", subscribed: true }), "On");
});

test("the server's key decodes from base64url, and a subscription's key is compared byte for byte", () => {
  const key = "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
  const bytes = base64urlBytes(key);
  assert.equal(bytes.length, 65);
  assert.equal(bytes[0], 4);
  assert.deepEqual([...base64urlBytes("_-8")], [0xff, 0xef]);
  assert.equal(sameBytes(bytes.slice().buffer, bytes), true);
  const other = bytes.slice();
  other[64] ^= 1;
  assert.equal(sameBytes(other.buffer, bytes), false);
  assert.equal(sameBytes(null, bytes), false);
  assert.equal(sameBytes(bytes.slice(1).buffer, bytes), false);
});

test("a tab counts as here while it's visible and used in the last five minutes", () => {
  const now = 1_000_000_000;
  assert.equal(isHere(true, now - 1000, now), true);
  assert.equal(isHere(true, now - USED_WITHIN_MS + 1, now), true);
  assert.equal(isHere(true, now - USED_WITHIN_MS, now), false);
  assert.equal(isHere(false, now, now), false);
});
