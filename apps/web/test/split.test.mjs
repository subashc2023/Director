// Tests for the dividers' math (app/split.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { moveDivider, readShares, sharesOf } from "../app/split.ts";

test("a divider moves room between its two panes and leaves the others", () => {
  const mins = [100, 50, 50];
  assert.deepEqual(moveDivider([500, 200, 300], 0, 40, mins), [540, 160, 300]);
  assert.deepEqual(moveDivider([500, 200, 300], 1, -30, mins), [500, 170, 330]);
  // Neither pane goes under its least size, however far the pointer goes.
  assert.deepEqual(moveDivider([500, 200, 300], 0, 1000, mins), [650, 50, 300]);
  assert.deepEqual(moveDivider([500, 200, 300], 0, -Infinity, mins), [100, 600, 300]);
  // With no room for both, nothing moves.
  assert.deepEqual(moveDivider([80, 40, 300], 0, 10, mins), [80, 40, 300]);
  assert.throws(() => moveDivider([500, 200], 1, 10, mins));
});

test("sizes become shares, and stored shares are kept only when they fit", () => {
  assert.deepEqual(sharesOf([500, 300, 400]), [0.417, 0.25, 0.333]);
  const fallback = [0.5, 0.5];
  assert.deepEqual(readShares([3, 1], fallback), [0.75, 0.25]);
  for (const junk of [null, "1,1", [1], [1, 1, 1], [1, 0], [1, -1], [1, Number.NaN], [1, "1"]]) {
    assert.deepEqual(readShares(junk, fallback), fallback, JSON.stringify(junk));
  }
});
