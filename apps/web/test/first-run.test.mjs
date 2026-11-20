// Tests for the first run's checklist (app/first-run.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import { firstRunSteps } from "../app/first-run.ts";

test("a new account is offered a key, then a machine", () => {
  assert.deepEqual(firstRunSteps({ chats: 0, providerReady: false, machines: 0 }), ["key", "machine"]);
});

test("each step goes once it's done", () => {
  assert.deepEqual(firstRunSteps({ chats: 0, providerReady: true, machines: 0 }), ["machine"]);
  assert.deepEqual(firstRunSteps({ chats: 0, providerReady: false, machines: 1 }), ["key"]);
  assert.deepEqual(firstRunSteps({ chats: 0, providerReady: true, machines: 2 }), []);
});

test("any chat ends the first run, whatever is left", () => {
  assert.deepEqual(firstRunSteps({ chats: 1, providerReady: false, machines: 0 }), []);
});
