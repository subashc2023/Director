// Tests for the count of what waits for you (app/needs-you.ts), which follows the Agents page.
import assert from "node:assert/strict";
import { test } from "vitest";
import { needsYou } from "../app/needs-you.ts";

let next = 1;
/** A session as the list streams it, with only what the count reads. */
const session = (fields) => ({
  id: next++,
  role: "foreman",
  parent_id: null,
  paused: null,
  awaiting_approval: null,
  awaiting_with: null,
  running: false,
  archived: false,
  schedule_id: null,
  ticket_id: null,
  shared: false,
  shared_by: null,
  ...fields,
});

test("nothing waits when no chat asks or is paused", () => {
  assert.equal(needsYou([]), 0);
  assert.equal(needsYou([session({}), session({ running: true })]), 0);
});

test("an ask counts while it is yours, not once an agent holds it", () => {
  const mine = session({ awaiting_approval: "call-1" });
  const held = session({ awaiting_approval: "call-2", awaiting_with: mine.id });
  assert.equal(needsYou([mine]), 1);
  assert.equal(needsYou([mine, held]), 1);
});

test("a paused agent counts, unless a turn runs in it or an ask waits in it", () => {
  const boss = session({});
  const worker = (fields) => session({ role: "worker", parent_id: boss.id, paused: "stopped", ...fields });
  assert.equal(needsYou([boss, worker({})]), 1);
  assert.equal(needsYou([boss, worker({ running: true })]), 0);
  // One chat, one count: its ask, not its pause.
  assert.equal(needsYou([boss, worker({ awaiting_approval: "call-1" })]), 1);
});

test("an archived agent, and everything below it, waits for nothing", () => {
  const boss = session({});
  const manager = session({ role: "manager", parent_id: boss.id, archived: true, paused: "stopped" });
  const worker = session({ role: "worker", parent_id: manager.id, awaiting_approval: "call-1" });
  assert.equal(needsYou([boss, manager, worker]), 0);
  assert.equal(needsYou([boss, { ...manager, archived: false }, worker]), 2);
  // A chat you started that is archived, with the ask of a hire under it.
  const old = session({ archived: true });
  assert.equal(needsYou([old, session({ role: "worker", parent_id: old.id, awaiting_approval: "call-2" })]), 0);
});

test("a chat with the Director counts as paused only once it has hired someone", () => {
  const alone = session({ paused: "budget" });
  assert.equal(needsYou([alone]), 0);
  const hirer = session({ paused: "budget" });
  const hired = session({ role: "manager", parent_id: hirer.id });
  assert.equal(needsYou([hirer, hired]), 1);
});

test("a scheduled run or a ticket that paused counts even though it hired no one", () => {
  assert.equal(needsYou([session({ paused: "unattended", schedule_id: 3 })]), 1);
  assert.equal(needsYou([session({ paused: "unattended", schedule_id: 3, running: true })]), 0);
  assert.equal(needsYou([session({ paused: "unattended", schedule_id: 3, archived: true })]), 0);
  assert.equal(needsYou([session({ paused: "budget", ticket_id: 4 })]), 1);
});
