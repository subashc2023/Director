// Tests for storage's figures (app/storage.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { formatBytes, percentFull, storageWarning, useText } from "../app/storage.ts";

test("a size is in decimal units with one decimal, as the daemon writes it, never split from its unit", () => {
  assert.equal(formatBytes(0), "0\xa0bytes");
  assert.equal(formatBytes(999), "999\xa0bytes");
  assert.equal(formatBytes(1_000), "1.0\xa0KB");
  assert.equal(formatBytes(444_123), "444.1\xa0KB");
  assert.equal(formatBytes(128_000_000), "128.0\xa0MB");
  assert.equal(formatBytes(2_000_000_000), "2.0\xa0GB");
});

test("a use reads against its limit, and the owner's has none", () => {
  assert.equal(useText({ bytes: 444_123, limit: 2_000_000_000 }), "444.1\xa0KB of 2.0\xa0GB · 0%");
  assert.equal(useText({ bytes: 1_640_000_000, limit: 2_000_000_000 }), "1.6\xa0GB of 2.0\xa0GB · 82%");
  assert.equal(useText({ bytes: 444_123, limit: null }), "444.1\xa0KB · no limit");
  assert.equal(percentFull({ bytes: 2_100_000_000, limit: 2_000_000_000 }), 105, "past the limit");
});

test("the account menu warns from 80%, never for the owner or when signed out", () => {
  assert.equal(storageWarning({ bytes: 1_599_999_999, limit: 2_000_000_000 }), null);
  assert.equal(storageWarning({ bytes: 1_600_000_000, limit: 2_000_000_000 }), "Storage 80%");
  assert.equal(storageWarning({ bytes: 2_100_000_000, limit: 2_000_000_000 }), "Storage 105%");
  assert.equal(storageWarning({ bytes: 9_000_000_000, limit: null }), null);
  assert.equal(storageWarning(null), null);
});
