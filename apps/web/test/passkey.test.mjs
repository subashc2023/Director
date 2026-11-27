// Tests for reading a new passkey's provider out of its authenticator data (app/passkey.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { aaguidOf } from "../app/passkey.ts";

/** Unpadded base64url of `bytes`. */
function base64url(bytes) {
  return Buffer.from(bytes).toString("base64url");
}

/** Authenticator data: the RP id's hash, `flags`, the counter, then `rest`. */
function authData(flags, rest = []) {
  return base64url([...new Array(32).fill(7), flags, 0, 0, 0, 0, ...rest]);
}

const BITWARDEN = [0xd5, 0x48, 0x82, 0x6e, 0x79, 0xb4, 0xdb, 0x40, 0xa3, 0xd8, 0x11, 0x11, 0x6f, 0x7e, 0x83, 0x49];

const tests = {
  "the AAGUID follows the counter when the credential's data is attached"() {
    const credential = { response: { authenticatorData: authData(0x45, [...BITWARDEN, 0, 16]) } };
    assert.equal(aaguidOf(credential), "d548826e79b4db40a3d811116f7e8349");
  },
  "without the attached-data flag, or the data, there's none"() {
    assert.equal(aaguidOf({ response: { authenticatorData: authData(0x05, [...BITWARDEN]) } }), null);
    assert.equal(aaguidOf({ response: { authenticatorData: authData(0x45) } }), null);
    assert.equal(aaguidOf({ response: {} }), null);
  },
};

for (const [name, run] of Object.entries(tests)) test(name, run);
