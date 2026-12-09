// Tests for the left sidebar's groups and a chat's tree dot (app/chat-groups.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { chatGroups, chatPath, rootOf, teamRootOf, THIS_COMPUTER } from "../app/chat-groups.ts";

let next = 1;
/** A session as the list streams it, idle, a chat you started with the Director unless told otherwise. */
const session = (fields) => ({
  id: next++,
  title: "chat",
  role: "foreman",
  parent_id: null,
  paused: null,
  awaiting_approval: null,
  awaiting_with: null,
  running: false,
  timer: null,
  jobs: [],
  folders: [],
  machine_id: null,
  starred: false,
  archived: false,
  schedule_id: null,
  ticket_id: null,
  shared: false,
  shared_by: null,
  updated_at: "2026-11-20T09:00:00.000Z",
  ...fields,
});
/** A chat you started on `folder` (on this computer unless `machine_id` says), and what hired under it. */
const manager = (folder, fields) => session({ role: "manager", folders: [folder], ...fields });
const hire = (parent, fields) => session({ role: "worker", parent_id: parent.id, ...fields });
const ids = (chats) => chats.map((chat) => chat.session.id);

test("chats group as starred, Director, machines by name with their projects, archived", () => {
  const star = manager("C:\\dev\\a", { starred: true });
  const talk = session({});
  const here = manager("C:\\dev\\b");
  const there = manager("/home/me/c", { machine_id: 2 });
  const old = manager("C:\\dev\\a", { archived: true });
  const groups = chatGroups([star, talk, here, there, old], [{ id: 2, name: "fedora" }]);
  assert.deepEqual(ids(groups.starred), [star.id]);
  assert.deepEqual(ids(groups.director), [talk.id]);
  assert.deepEqual(ids(groups.archived), [old.id]);
  // "This computer" sorts among the names like any other; a starred or archived chat is in no project.
  assert.deepEqual(
    groups.machines.map((m) => [m.name, m.projects.map((p) => p.label)]),
    [
      ["fedora", ["c"]],
      [THIS_COMPUTER, ["b"]],
    ],
  );
});

test("a machine the list doesn't name is shown by its id", () => {
  const groups = chatGroups([manager("/x", { machine_id: 9 })], []);
  assert.equal(groups.machines[0]?.name, "Machine 9");
});

test("machines and projects sort by name, chats newest first", () => {
  const old = manager("C:\\dev\\zed", { updated_at: "2026-11-20T08:00:00.000Z" });
  const fresh = manager("C:\\dev\\zed", { updated_at: "2026-11-20T10:00:00.000Z" });
  const alpha = manager("C:\\dev\\alpha");
  const groups = chatGroups([old, fresh, alpha], []);
  const [machine] = groups.machines;
  assert.deepEqual(
    machine?.projects.map((p) => p.label),
    ["alpha", "zed"],
  );
  assert.deepEqual(ids(machine?.projects[1]?.chats ?? []), [fresh.id, old.id]);
});

test("two projects with one name show their parents, and keep the full path", () => {
  const one = manager("C:\\work\\site");
  const two = manager("C:\\home\\site");
  const lone = manager("C:\\dev\\other");
  const [machine] = chatGroups([one, two, lone], []).machines;
  assert.deepEqual(
    machine?.projects.map((p) => [p.label, p.path]),
    [
      ["home/site", "C:\\home\\site"],
      ["other", "C:\\dev\\other"],
      ["work/site", "C:\\work\\site"],
    ],
  );
  // The same name on another machine isn't a clash.
  const far = manager("/srv/site", { machine_id: 3 });
  const groups = chatGroups([one, far], [{ id: 3, name: "far" }]);
  assert.deepEqual(
    groups.machines.map((m) => m.projects.map((p) => p.label)),
    [["site"], ["site"]],
  );
});

test("a hire is not listed; it counts in its chat's dot", () => {
  const boss = manager("C:\\dev\\a");
  const worker = hire(boss, { running: true });
  const groups = chatGroups([boss, worker], []);
  assert.deepEqual(ids(groups.machines[0]?.projects[0]?.chats ?? []), [boss.id]);
  assert.equal(groups.machines[0]?.projects[0]?.chats[0]?.dot?.label, "Working");
});

test("a chat's dot is the strongest thing in its tree", () => {
  const dotOf = (...members) => chatGroups(members, []).director[0]?.dot?.label ?? null;
  const boss = session({});
  const mid = hire(boss, { role: "manager" });
  const deep = (fields) => hire(mid, fields);
  assert.equal(dotOf(boss, mid, deep({})), null);
  assert.equal(dotOf(boss, mid, deep({ timer: {} })), "Waiting");
  // An ask an agent holds names the holder; a turn running outranks it.
  const asking = deep({ awaiting_approval: "c1", awaiting_with: mid.id });
  assert.equal(dotOf(boss, mid, asking), "Asks chat");
  assert.equal(dotOf(boss, mid, asking, hire(boss, { running: true })), "Working");
  // What needs you outranks a running turn: an ask you hold, or an agent paused for you.
  const yours = deep({ awaiting_approval: "c2" });
  assert.equal(dotOf(boss, mid, yours, hire(boss, { running: true })), "Needs you");
  const stopped = deep({ paused: "budget" });
  assert.equal(dotOf(boss, mid, stopped, hire(boss, { running: true })), "Needs you");
  // A chat that hired no one and is paused is just a paused chat.
  assert.equal(dotOf(session({ paused: "budget" })), "Waiting for money");
  // An archived agent was stopped, and so is everything below it: nothing there lights the dot.
  assert.equal(dotOf(boss, { ...mid, archived: true }, yours), null);
});

test("rootOf finds the chat you started from any agent in its tree", () => {
  const boss = session({});
  const mid = hire(boss, {});
  const deep = hire(mid, {});
  const other = session({});
  const all = [boss, mid, deep, other];
  assert.equal(rootOf(all, deep.id)?.id, boss.id);
  assert.equal(rootOf(all, other.id)?.id, other.id);
  assert.equal(rootOf(all, Number.NaN), undefined);
  // Only a tree with a hire has a team view, whichever agent of it is open.
  assert.equal(teamRootOf(all, deep.id)?.id, boss.id);
  assert.equal(teamRootOf(all, boss.id)?.id, boss.id);
  assert.equal(teamRootOf(all, other.id), undefined);
});

test("from the team view the chat list opens a chat's team view, while it has one", () => {
  const boss = session({});
  const worker = hire(boss, {});
  const lone = session({});
  const all = [boss, worker, lone];
  assert.equal(chatPath(all, boss.id, true), `/team/${boss.id}`);
  assert.equal(chatPath(all, lone.id, true), `/chat/${lone.id}`);
  assert.equal(chatPath(all, boss.id, false), `/chat/${boss.id}`);
});
