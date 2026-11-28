// Tests for the schedule editor's numbers (app/schedule-form.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { dollarsText, monthlyMost, parseDollars } from "../app/schedule-form.ts";

test("dollars typed become nanodollars, and only an amount above zero does", () => {
  assert.equal(parseDollars("1.50"), 1_500_000_000);
  assert.equal(parseDollars(" $2 "), 2_000_000_000);
  assert.equal(parseDollars(".25"), 250_000_000);
  assert.equal(parseDollars("0.000000001"), 1);
  for (const bad of ["", "0", "0.00", "-1", "abc", "1,5", "1.2.3", "1e3"]) assert.equal(parseDollars(bad), null, bad);
});

test("a budget shows as plain dollars, and reads back the same", () => {
  assert.equal(dollarsText(1_500_000_000), "1.5");
  assert.equal(dollarsText(250_000_000), "0.25");
  assert.equal(parseDollars(dollarsText(250_000_000)), 250_000_000);
});

test("the most a month costs is the budget times the runs", () => {
  assert.equal(monthlyMost(1_000_000_000, 127), Math.round((7 * 52 * 1_000_000_000) / 12));
  assert.equal(monthlyMost(3_000_000_000, 1), 13_000_000_000);
});
