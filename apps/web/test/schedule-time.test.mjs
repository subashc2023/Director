// Tests for the weekly times of schedules (app/schedule-time.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { clock, daysLabel, localToUtc, parseClock, runsPerMonth, timeUntil, utcToLocal } from "../app/schedule-time.ts";

const MON = 1;
const SAT = 32;
const SUN = 64;
const hm = (h, m = 0) => h * 60 + m;

test("a local time east of UTC that crosses midnight moves to the day before", () => {
  // Monday 01:00 at UTC+2 (offset -120) is Sunday 23:00 UTC.
  assert.deepEqual(localToUtc({ days: MON, minute: hm(1) }, -120), { days: SUN, minute: hm(23) });
});

test("a local time west of UTC that crosses midnight moves to the day after", () => {
  // Sunday 23:30 at UTC-5 (offset 300) is Monday 04:30 UTC.
  assert.deepEqual(localToUtc({ days: SUN, minute: hm(23, 30) }, 300), { days: MON, minute: hm(4, 30) });
});

test("a time that stays in its day keeps its days", () => {
  assert.deepEqual(localToUtc({ days: 0b0011111, minute: hm(12) }, 0), { days: 0b0011111, minute: hm(12) });
  assert.deepEqual(localToUtc({ days: MON, minute: hm(12) }, 60), { days: MON, minute: hm(13) });
});

test("every day set shifts together, wrapping Sunday to Monday", () => {
  // Saturday and Sunday at 23:00 UTC-5 become Sunday and Monday 04:00 UTC.
  assert.deepEqual(localToUtc({ days: SAT | SUN, minute: hm(23) }, 300), { days: SUN | MON, minute: hm(4) });
  assert.deepEqual(localToUtc({ days: 127, minute: hm(23) }, 300), { days: 127, minute: hm(4) });
});

test("half-hour and 45-minute offsets", () => {
  // India, UTC+5:30: Monday 03:00 is Sunday 21:30 UTC.
  assert.deepEqual(localToUtc({ days: MON, minute: hm(3) }, -330), { days: SUN, minute: hm(21, 30) });
  // Nepal, UTC+5:45: Monday 05:30 is Sunday 23:45 UTC.
  assert.deepEqual(localToUtc({ days: MON, minute: hm(5, 30) }, -345), { days: SUN, minute: hm(23, 45) });
  assert.deepEqual(utcToLocal({ days: SUN, minute: hm(23, 45) }, -345), { days: MON, minute: hm(5, 30) });
});

test("UTC to local is the other way round", () => {
  assert.deepEqual(utcToLocal({ days: SUN, minute: hm(23) }, -120), { days: MON, minute: hm(1) });
  assert.deepEqual(utcToLocal({ days: MON, minute: hm(4, 30) }, 300), { days: SUN, minute: hm(23, 30) });
});

test("a round trip gives the same time at every offset", () => {
  for (const offset of [-840, -345, -330, -120, 0, 60, 210, 300, 720]) {
    for (const days of [1, 64, 65, 0b0101010, 127]) {
      for (const minute of [0, 1, 719, 1439]) {
        const local = { days, minute };
        assert.deepEqual(utcToLocal(localToUtc(local, offset), offset), local);
        assert.deepEqual(localToUtc(utcToLocal(local, offset), offset), local);
      }
    }
  }
});

test("a day set has a short label", () => {
  assert.equal(daysLabel(127), "Every day");
  assert.equal(daysLabel(0b0011111), "Weekdays");
  assert.equal(daysLabel(0b1100000), "Weekends");
  assert.equal(daysLabel(0b0010101), "Mon, Wed, Fri");
  assert.equal(daysLabel(SUN), "Sun");
});

test("runs a month is the days a week times 52 over 12", () => {
  assert.equal(runsPerMonth(127), (7 * 52) / 12);
  assert.ok(Math.abs(runsPerMonth(MON) - 52 / 12) < 1e-9);
});

test("a clock reads and writes HH:MM", () => {
  assert.equal(clock(hm(2)), "02:00");
  assert.equal(clock(hm(23, 5)), "23:05");
  assert.equal(parseClock("02:00"), 120);
  assert.equal(parseClock(""), null);
  assert.equal(parseClock("24:00"), null);
});

test("a time ahead reads as how far off it is", () => {
  const now = Date.parse("2026-11-28T10:00:00Z");
  const at = (ms) => new Date(now + ms).toISOString();
  assert.equal(timeUntil(at(-5000), now), "now");
  assert.equal(timeUntil(at(30_000), now), "in under a minute");
  assert.match(timeUntil(at(5 * 60_000), now), /^in 5 min/);
  assert.match(timeUntil(at(3 * 3_600_000), now), /^in 3 hr/);
  assert.match(timeUntil(at(2 * 86_400_000), now), /^in 2 days/);
});
