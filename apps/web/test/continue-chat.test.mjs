// Tests for Continue in my chat's file (app/continue-chat.ts): a shared chat as Markdown.
import assert from "node:assert/strict";
import { test } from "vitest";
import { chatMarkdown, markdownName } from "../app/continue-chat.ts";

const AT = "2026-12-02T10:00:00Z";
const user = (id, text, more = {}) => ({
  kind: "user",
  id,
  text,
  files: [],
  from: null,
  created_at: AT,
  versions: [id],
  ...more,
});
const reply = (id, text, more = {}) => ({
  kind: "assistant",
  id,
  text,
  thinking: null,
  tool_calls: [],
  model: "m",
  cost: null,
  prompt_tokens: null,
  completion_tokens: null,
  created_at: AT,
  to_user: false,
  ...more,
});

test("a shared chat's file holds what was said, without the tools, their results or the thinking", () => {
  const session = { title: "Weekend at the lake", shared_by: "Ann", role: "foreman" };
  const entries = [
    user(1, "Plan a trip", { files: [{ id: 1, name: "map.png", kind: "png", bytes: 3 }] }),
    reply(2, null, { tool_calls: [{ id: "c", name: "web_search", arguments: "{}" }], thinking: "Hmm" }),
    { kind: "tool_result", id: 3, tool_call_id: "c", tool_name: "web_search", text: "secret results", is_error: false },
    reply(4, "Saturday at 9."),
    user(5, "worker #3 (Cabins) reports: booked.", { from: 3 }),
    { kind: "notice", id: 6, text: "Stopped.", created_at: AT },
  ];
  const expected = [
    "# Weekend at the lake",
    "Shared by Ann. Tool calls and their results are left out.",
    "**Ann:** Plan a trip\n\n_Files: map.png_",
    "**Director:** Saturday at 9.",
    "**Agent:** worker #3 (Cabins) reports: booked.",
  ];
  assert.equal(chatMarkdown(session, entries), `${expected.join("\n\n")}\n`);
});

test("its name is the chat's title, without what a file name can't hold", () => {
  assert.equal(markdownName("Weekend at the lake: day 1/2"), "Weekend at the lake day 12.md");
  assert.equal(markdownName("??"), "chat.md");
});
