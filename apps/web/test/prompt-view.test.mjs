// Tests for the Prompt tab's pure helpers (app/prompt-view.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { promptHref, sizeLine, sizeOf, writer } from "../app/prompt-view.ts";

test("the footer rounds tokens to the hundred and counts four characters to one", () => {
  const view = { fixed: { chars: 3000 }, yours: { chars: 4600 }, tool_chars: 28_400 };
  assert.equal(sizeLine(view), "≈ 1,900 tokens before tools; tools ≈ 7,100");
  assert.equal(
    sizeLine({ fixed: { chars: 200 }, yours: { chars: 0 }, tool_chars: 0 }),
    "≈ 50 tokens before tools; tools ≈ 0",
  );
});

test("agents and soul are yours, the other notes the Director's", () => {
  assert.equal(writer({ source: "note", label: "agents" }), "You");
  assert.equal(writer({ source: "note", label: "soul" }), "You");
  assert.equal(writer({ source: "note", label: "memory" }), "Director");
  assert.equal(writer({ source: "note", label: "user" }), "Director");
  assert.equal(writer({ source: "machines", label: "Machines" }), "You");
});

test("a size is against its cap, or empty", () => {
  assert.equal(sizeOf({ chars: 0, cap: 6000 }), "empty");
  assert.equal(sizeOf({ chars: 1200, cap: 6000 }), "1,200 / 6,000");
  assert.equal(sizeOf({ chars: 640, cap: null }), "640");
});

test("the tab's link names the kind, and the team when there is one", () => {
  assert.equal(promptHref("director", null), "/prompt?kind=director");
  assert.equal(promptHref("pr-writer", 3), "/prompt?kind=pr-writer&team=3");
});
