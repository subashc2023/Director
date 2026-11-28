// Tests for the status vocabulary (app/status.ts): each state maps to one dot, in order of
// precedence, with the same words in the chat list and on the Agents page.
import assert from "node:assert/strict";
import { test } from "vitest";
import { boardDot, keyDot, machineDot, pausedNote, sessionDot } from "../app/status.ts";

/** A session as the list streams it, with only what the dot reads; idle unless told otherwise. */
const session = (fields) => ({
  running: false,
  awaiting_approval: null,
  awaiting_with: null,
  paused: null,
  timer: null,
  jobs: [],
  ...fields,
});
const titles = new Map([[7, "Researcher"]]);
const WORKING = { tone: "info", shape: "pulse", label: "Working" };
const NEEDS_YOU = { tone: "accent", shape: "solid", label: "Needs you" };
const ASKS = { tone: "muted", shape: "ring", label: "Asks Researcher" };
const WAITING = { tone: "muted", shape: "ring", label: "Waiting" };

test("a chat's dot: working, then an ask, then paused, then waiting; none when idle", () => {
  assert.equal(sessionDot(session({}), titles), null);
  assert.deepEqual(sessionDot(session({ timer: "2026-11-20T09:00:00Z" }), titles), WAITING);
  assert.deepEqual(sessionDot(session({ jobs: [{ id: 1 }] }), titles), WAITING);
  assert.deepEqual(sessionDot(session({ paused: "budget", jobs: [{ id: 1 }] }), titles), {
    tone: "muted",
    shape: "solid",
    label: "Out of budget",
  });
  assert.deepEqual(sessionDot(session({ awaiting_approval: "call-1", paused: "stopped" }), titles), NEEDS_YOU);
  assert.deepEqual(sessionDot(session({ awaiting_approval: "call-1", awaiting_with: 7 }), titles), ASKS);
  assert.equal(sessionDot(session({ awaiting_approval: "call-1", awaiting_with: 9 }), titles).label, "Asks #9");
  assert.deepEqual(sessionDot(session({ running: true, awaiting_approval: "call-1" }), titles), WORKING);
});

test("an agent's dot on the Agents page matches the chat list's", () => {
  assert.deepEqual(boardDot({ kind: "working" }, titles), WORKING);
  assert.deepEqual(boardDot({ kind: "asking", call_id: "c", held_by: null }, titles), NEEDS_YOU);
  assert.deepEqual(boardDot({ kind: "asking", call_id: "c", held_by: 7 }, titles), ASKS);
  assert.deepEqual(boardDot({ kind: "paused", why: "unattended" }, titles), {
    tone: "muted",
    shape: "solid",
    label: "Out of turns",
  });
  assert.deepEqual(boardDot({ kind: "waiting" }, titles), WAITING);
  assert.equal(boardDot({ kind: "idle" }, titles), null);
});

test("a machine is online or offline, and a key set, not set or unreadable", () => {
  assert.deepEqual(machineDot({ online: true }), { tone: "success", shape: "solid", label: "Online" });
  assert.deepEqual(machineDot({ online: false }), { tone: "muted", shape: "ring", label: "Offline" });
  assert.equal(keyDot({ source: "saved" }).label, "Set");
  assert.equal(keyDot({ source: "environment" }).label, "Set");
  assert.deepEqual(keyDot({ source: "missing" }), { tone: "muted", shape: "ring", label: "Not set" });
  assert.deepEqual(keyDot({ source: "unreadable" }), { tone: "danger", shape: "solid", label: "Unreadable" });
});

test("the pause note says the account's limit on turns, the usual one while it loads", () => {
  assert.match(pausedNote("unattended", null, 25), /^Paused after 25 turns on its own/);
  assert.match(pausedNote("unattended", null, null), /^Paused after 100 turns on its own/);
});

test("a chat with the Director paused on budget names its allowance; an agent says to raise it", () => {
  assert.match(
    pausedNote("budget", { parent_id: null, budget: 2_000_000_000 }, null),
    /^Paused at its \$2\.00 allowance/,
  );
  assert.match(pausedNote("budget", { parent_id: 4, budget: 2_000_000_000 }, null), /^Paused: its budget ran short/);
  assert.match(pausedNote("stopped", null, null), /^Paused: you stopped it/);
});
