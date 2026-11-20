// Tests for the status vocabulary (app/status.ts): each state maps to one dot, in order of precedence.
import assert from "node:assert/strict";
import { test } from "node:test";
import { boardDot, boardText, sessionDot } from "../app/status.ts";

/** A session as the list streams it, with only what the dot reads; idle unless told otherwise. */
const session = (fields) => ({ running: false, awaiting_approval: null, paused: null, timer: null, jobs: [], ...fields });
const titles = new Map([[7, "Researcher"]]);

test("a chat's dot: working, then an ask, then paused, then waiting; none when idle", () => {
  assert.equal(sessionDot(session({})), null);
  assert.deepEqual(sessionDot(session({ timer: "2026-11-20T09:00:00Z" })), { tone: "muted", shape: "ring", label: "waiting" });
  assert.deepEqual(sessionDot(session({ jobs: [{ id: 1 }] })), { tone: "muted", shape: "ring", label: "waiting" });
  assert.deepEqual(sessionDot(session({ paused: "stopped", jobs: [{ id: 1 }] })), { tone: "muted", shape: "solid", label: "paused" });
  assert.deepEqual(sessionDot(session({ awaiting_approval: "call-1", paused: "stopped" })), {
    tone: "accent",
    shape: "ring",
    label: "needs approval",
  });
  assert.deepEqual(sessionDot(session({ running: true, awaiting_approval: "call-1" })), {
    tone: "accent",
    shape: "pulse",
    label: "working",
  });
});

test("an agent's dot has the Agents page's words, and an ask names who holds it", () => {
  assert.deepEqual(boardDot({ kind: "working" }, titles), { tone: "accent", shape: "pulse", label: "Working" });
  assert.deepEqual(boardDot({ kind: "asking", call_id: "c", held_by: null }, titles), {
    tone: "accent",
    shape: "ring",
    label: "Asks you",
  });
  assert.equal(boardDot({ kind: "asking", call_id: "c", held_by: 7 }, titles).label, "Asks Researcher");
  assert.equal(boardDot({ kind: "asking", call_id: "c", held_by: 9 }, titles).label, "Asks #9");
  assert.deepEqual(boardDot({ kind: "paused", why: "budget" }, titles), { tone: "muted", shape: "solid", label: "Out of budget" });
  assert.deepEqual(boardDot({ kind: "waiting" }, titles), { tone: "muted", shape: "ring", label: "Waiting" });
  assert.equal(boardDot({ kind: "idle" }, titles), null);
  assert.equal(boardText({ kind: "idle" }, titles), "Idle");
});
