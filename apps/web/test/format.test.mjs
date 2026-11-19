// Tests for the shared formatters (app/format.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { compactTokens, formatDateTime } from "../app/format.ts";

test("a token count has a lowercase k, one decimal at most, and M from a million", () => {
  assert.equal(compactTokens(812), "812");
  assert.equal(compactTokens(94_800), "94.8k");
  assert.equal(compactTokens(272_000), "272k");
  assert.equal(compactTokens(1_000_000), "1M");
  assert.equal(compactTokens(1_050_000), "1.05M");
});

test("no time is a dash", () => {
  assert.equal(formatDateTime(null), "–");
});
