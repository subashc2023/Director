// Tests for the help a sign-in shows when this device can't reach a passkey (app/passkey-help.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { deviceKind, passkeyHelp } from "../app/passkey-help.ts";

const IPHONE =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
const IPAD_AS_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15";
const ANDROID =
  "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

const tests = {
  "a device's kind follows its system, and an iPad passing as a Mac has touch"() {
    assert.equal(deviceKind(IPHONE, 5), "apple");
    assert.equal(deviceKind(IPAD_AS_MAC, 5), "apple");
    assert.equal(deviceKind(IPAD_AS_MAC, 0), "computer");
    assert.equal(deviceKind(ANDROID, 5), "android");
  },
  "a password manager is turned on in the system's own settings"() {
    const [bitwarden, other] = passkeyHelp(["Bitwarden"], "apple");
    assert.match(bitwarden, /^Bitwarden: .*AutoFill & Passwords.*Bitwarden/);
    assert.match(other, /Another password manager/);
    assert.match(passkeyHelp(["1Password"], "android")[0], /Passwords, passkeys & accounts/);
    assert.match(passkeyHelp(["Dashlane"], "computer")[0], /browser extension/);
  },
  "each provider gets one line, then one for anything else"() {
    const lines = passkeyHelp(["iCloud Keychain", "Windows Hello"], "computer");
    assert.equal(lines.length, 3);
    assert.match(lines[0], /scan with your iPhone/);
    assert.match(lines[1], /stays on the computer/);
    assert.match(lines[2], /use a phone/);
    assert.equal(passkeyHelp([], "android").length, 1);
  },
};

for (const [name, run] of Object.entries(tests)) test(name, run);
