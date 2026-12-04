import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { ChatEntry } from "../app/bindings/ChatEntry";
import type { Approval, LiveCall } from "../app/entry-view";
import type { MessageActions } from "../app/message-actions";
import { type Fold, Transcript } from "../app/transcript";
import { InShell, reply, shellState, stubLayout, userEntry } from "./support/shell";

const actions: MessageActions = {
  resendBlocked: null,
  switchBlocked: null,
  showVersion: () => {},
  sendVersion: async () => true,
};

function show(
  entries: ChatEntry[],
  {
    running = false,
    live = null as LiveCall | null,
    approval = null as Approval | null,
    fold = null as Fold | null,
  } = {},
) {
  return render(
    <InShell value={shellState()}>
      <Transcript
        sessionId={7}
        entries={entries}
        running={running}
        live={live}
        approval={approval}
        rerun={{ blocked: null, run: () => {} }}
        actions={actions}
        fold={fold}
      />
    </InShell>,
  );
}

type Reply = Extract<ChatEntry, { kind: "assistant" }>;

/** A message agent `from` wrote to the chat. */
function agentEntry(id: number, from: number, text: string, at = "2026-12-04T10:00:00.000Z"): ChatEntry {
  return { kind: "user", id, text, files: [], from, created_at: at, versions: [id] };
}

/** A reply with calls `calls`, as (id, name, arguments). */
function calling(id: number, text: string | null, calls: [string, string, string][]): ChatEntry {
  const tool_calls = calls.map(([callId, name, args]) => ({ id: callId, name, arguments: args }));
  return { ...(reply(id, "") as Reply), text, tool_calls };
}

beforeEach(stubLayout);

test("a tool call waiting for approval shows Allow and Deny, which answer it", () => {
  const decide = vi.fn();
  const asks: ChatEntry = {
    ...(reply(2, "") as Extract<ChatEntry, { kind: "assistant" }>),
    text: null,
    tool_calls: [{ id: "call-1", name: "shell", arguments: '{"command":"ls"}' }],
  };
  show([userEntry(1, "List the files"), asks], {
    approval: { callId: "call-1", review: null, deciding: false, decide },
  });
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  expect(decide).toHaveBeenCalledWith(true);
  fireEvent.click(screen.getByRole("button", { name: "Deny" }));
  expect(decide).toHaveBeenLastCalledWith(false);
});

test("each user message starts a turn, and the streamed reply shows under the last while it runs", () => {
  const live: LiveCall = { call: 1, thinking: "", text: "Still typing", entry: null, waiting: false };
  const { container } = show([userEntry(1, "One"), reply(2, "First answer"), userEntry(3, "Two")], {
    running: true,
    live,
  });
  const turns = container.querySelectorAll("section.turn");
  expect([...turns].map((turn) => turn.getAttribute("data-turn"))).toEqual(["1", "3"]);
  expect(turns[0]?.textContent).toContain("First answer");
  expect(turns[1]?.textContent).toContain("Still typing");
});

test("in a chat nobody hired, agents' turns fold into one row, and the reply that ended the work shows", () => {
  const ended: ChatEntry = {
    ...(reply(6, "All built.") as Reply),
    to_user: true,
    created_at: "2026-12-04T10:14:00.000Z",
  };
  const { container } = show(
    [
      userEntry(1, "Build it"),
      reply(2, "Hired a worker."),
      agentEntry(3, 9, "Report from worker #9 (a):\n\nPart one done."),
      reply(4, "Noting part one."),
      agentEntry(5, 9, "Report from worker #9 (a):\n\nPart two done.", "2026-12-04T10:13:00.000Z"),
      ended,
    ],
    { fold: { working: 0 } },
  );
  const text = () => container.textContent;
  expect(text()).toContain("Hired a worker.");
  expect(text()).toContain("All built.");
  expect(text()).not.toContain("Noting part one.");
  expect(text()).not.toContain("Part one done.");
  expect(screen.getByRole("link", { name: "Team" }).getAttribute("href")).toBe("/team/7");

  fireEvent.click(screen.getByRole("button", { name: "14 min · 2 reports" }));
  expect(text()).toContain("Noting part one.");
  expect(text()).toContain("Part two done.");
});

test("what the Director tells the user shows while agents work, under a row that says they do", () => {
  const { container } = show(
    [
      userEntry(1, "Buy the domain"),
      reply(2, "Hired a buyer."),
      agentEntry(3, 9, "Report from worker #9 (b):\n\nWhich account?"),
      calling(4, "Asking the user.", [["t1", "user_tell", '{"text":"Which account pays?"}']]),
    ],
    { fold: { working: 2 } },
  );
  expect(screen.getByRole("button", { name: "Working · 2 agents" })).toBeTruthy();
  expect(container.textContent).toContain("Which account pays?");
  expect(container.textContent).not.toContain("Asking the user.");
  expect(container.textContent).not.toContain("user_tell");
});

test("a call waiting for approval in a folded turn still shows Allow and Deny", () => {
  const decide = vi.fn();
  show(
    [
      userEntry(1, "Ship it"),
      agentEntry(2, 9, "Report from worker #9 (c):\n\nReady."),
      calling(3, null, [["call-1", "shell_run", '{"command":"git push"}']]),
    ],
    { fold: { working: 0 }, approval: { callId: "call-1", review: null, deciding: false, decide } },
  );
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  expect(decide).toHaveBeenCalledWith(true);
});

test("a hire's own chat shows every report whole", () => {
  const { container } = show([agentEntry(1, 3, "Brief from director #3 (d):\n\nDo it."), reply(2, "Done.")]);
  expect(container.textContent).toContain("Do it.");
  expect(screen.queryByRole("link", { name: "Team" })).toBeNull();
});
