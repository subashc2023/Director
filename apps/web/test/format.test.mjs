// Tests for the shared formatters (app/format.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { compactionLabel, compactTokens, formatDateTime, ledgerTokens } from "../app/format.ts";

test("a token count has a lowercase k, one decimal at most, and M from a million", () => {
  assert.equal(compactTokens(812), "812");
  assert.equal(compactTokens(94_800), "94.8k");
  assert.equal(compactTokens(272_000), "272k");
  assert.equal(compactTokens(1_000_000), "1M");
  assert.equal(compactTokens(1_050_000), "1.05M");
});

test("a ledger's token count keeps 2 decimals of k and 3 of M and B, moving up when it rounds to 1,000", () => {
  assert.equal(ledgerTokens(0), "0");
  assert.equal(ledgerTokens(999), "999");
  assert.equal(ledgerTokens(1_000), "1.00k");
  assert.equal(ledgerTokens(18_137), "18.14k");
  assert.equal(ledgerTokens(999_994), "999.99k");
  assert.equal(ledgerTokens(999_995), "1.000M");
  assert.equal(ledgerTokens(2_431_786), "2.432M");
  assert.equal(ledgerTokens(999_999_999), "1.000B");
  assert.equal(ledgerTokens(1_234_567_890), "1.235B");
});

test("the compaction line names the first warning, the step between them and the compaction", () => {
  assert.equal(compactionLabel([64_000, 76_800, 89_600], 96_000), "Warns from 64k, every 12.8k · Compacts at 96k");
  assert.equal(compactionLabel([300_000, 400_000, 500_000], 750_000), "Warns from 300k, every 100k · Compacts at 750k");
  assert.equal(compactionLabel([200_000], 272_000), "Warns at 200k · Compacts at 272k");
  assert.equal(compactionLabel([], 3_616), "Compacts at 3.6k");
});

test("no time is a dash", () => {
  assert.equal(formatDateTime(null), "–");
});
