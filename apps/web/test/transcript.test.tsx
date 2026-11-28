import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { ChatEntry } from "../app/bindings/ChatEntry";
import type { Approval, LiveCall } from "../app/entry-view";
import type { MessageActions } from "../app/message-actions";
import { Transcript } from "../app/transcript";
import { InShell, reply, shellState, stubLayout, userEntry } from "./support/shell";

const actions: MessageActions = {
  resendBlocked: null,
  switchBlocked: null,
  showVersion: () => {},
  sendVersion: async () => true,
};

function show(
  entries: ChatEntry[],
  { running = false, live = null as LiveCall | null, approval = null as Approval | null } = {},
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
      />
    </InShell>,
  );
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
