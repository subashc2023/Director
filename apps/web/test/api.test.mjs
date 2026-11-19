// Tests for what a request that got no response says (app/api.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { noResponse } from "../app/api.ts";

const origin = "https://director.example";

test("a request the daemon took and didn't answer says how long it waited", () => {
  // What AbortSignal.timeout rejects fetch with.
  assert.equal(
    noResponse(new DOMException("signal timed out", "TimeoutError"), origin).message,
    "directord didn't answer within 45 seconds",
  );
});

test("a request nothing answered says where it went", () => {
  // What fetch rejects with when nothing answers at all.
  assert.equal(
    noResponse(new TypeError("Failed to fetch"), origin).message,
    "Can't reach directord at https://director.example: Failed to fetch",
  );
});
