// Tests for the Agents page's cards (app/projects.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { archivedIds, cards, projectHue, share } from "../app/projects.ts";

/** An agent as the board lists it, idle and hired by nobody unless told otherwise. */
const agent = (id, fields) => ({
  id,
  hired_by: null,
  level: 0,
  role: "worker",
  agent_type: null,
  title: `Agent ${id}`,
  provider: "openrouter",
  model: "m",
  machine: null,
  folders: [],
  state: { kind: "idle" },
  archived: false,
  budget: null,
  spent: null,
  last_active: "2026-11-20T09:00:00.000Z",
  last_report: null,
  context: null,
  cache_percent: null,
  ...fields,
});

test("a folder keeps its colour, and folders spread over the four", () => {
  assert.equal(projectHue("C:\\dev\\Director"), projectHue("C:\\dev\\Director"));
  const hues = new Set(["C:\\a", "C:\\b", "C:\\c", "C:\\d", "/home/x", "/srv/y", "D:\\w", "E:\\z"].map(projectHue));
  assert.ok(hues.size >= 3, `${[...hues]}`);
  for (const hue of hues) assert.ok([1, 2, 3, 4].includes(hue));
});

test("a card for each Director chat and manager, its hires as rows; what needs you first", () => {
  const board = [
    agent(1, { role: "foreman" }),
    agent(2, { role: "manager", hired_by: 1, level: 1, folders: ["C:\\w", "C:\\x"] }),
    agent(3, { hired_by: 2, level: 2 }),
    agent(4, { hired_by: 1, level: 1 }),
    agent(5, { role: "manager", folders: ["C:\\p"] }),
    agent(6, { hired_by: 5, level: 1, state: { kind: "asking", call_id: "c", held_by: null } }),
    // Its hirer isn't listed (past the cap): a card of its own.
    agent(7, { hired_by: 99, level: 1 }),
  ];
  const shown = cards(board).map((card) => [
    card.agent.id,
    card.hires.map((hire) => hire.id),
    card.project,
    card.needsYou,
  ]);
  assert.deepEqual(shown, [
    [5, [6], "C:\\p", true],
    [1, [2, 4], null, false],
    [2, [3], "C:\\w", false],
    [7, [], null, false],
  ]);
  // An ask an agent holds for its hire doesn't wait for you; a pause does.
  const held = [agent(1, { role: "foreman", state: { kind: "asking", call_id: "c", held_by: 9 } })];
  assert.equal(cards(held)[0].needsYou, false);
  const paused = [agent(1, { role: "foreman", state: { kind: "paused", why: "budget" } })];
  assert.equal(cards(paused)[0].needsYou, true);
});

test("archived agents fold to the end and need nothing, with what is below them", () => {
  const board = [
    agent(1, { role: "foreman" }),
    agent(2, { role: "manager", hired_by: 1, level: 1, archived: true, state: { kind: "paused", why: "stopped" } }),
    // Below an archived manager, so archived with it though not marked.
    agent(3, { hired_by: 2, level: 2, state: { kind: "asking", call_id: "c", held_by: null } }),
    agent(4, { role: "manager", folders: ["C:\\p"], state: { kind: "paused", why: "budget" } }),
  ];
  assert.deepEqual([...archivedIds(board)], [2, 3]);
  const shown = cards(board).map((card) => [card.agent.id, card.needsYou, card.archived]);
  assert.deepEqual(shown, [
    [4, true, false],
    [1, false, false],
    [2, false, true],
  ]);
});

test("a meter's share is clamped, and none without a whole", () => {
  assert.equal(share(31, 100), 0.31);
  assert.equal(share(150, 100), 1);
  assert.equal(share(5, null), null);
  assert.equal(share(5, 0), null);
});
