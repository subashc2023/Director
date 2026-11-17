// Tests for what a request that got no response says (app/api.ts).
import assert from "node:assert/strict";
import { noResponse } from "../app/api.ts";

const origin = "https://director.example";
// What AbortSignal.timeout rejects fetch with: the daemon took the request and didn't answer.
assert.equal(
  noResponse(new DOMException("signal timed out", "TimeoutError"), origin).message,
  "directord didn't answer within 45 seconds",
);
// What fetch rejects with when nothing answers at all.
assert.equal(
  noResponse(new TypeError("Failed to fetch"), origin).message,
  "Can't reach directord at https://director.example: Failed to fetch",
);

console.log("api: OK (2 checks)");
