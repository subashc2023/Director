import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Session } from "../app/bindings/Session";
import { ChatMenu, shareQuestion } from "../app/chat-menu";
import { confirmDialog } from "../app/dialogs";
import type { UsableTeam } from "../app/teams";
import { ok, stubFetch } from "./support/fetch";
import { InShell, session, shellState } from "./support/shell";
import { settle } from "./support/time";

vi.mock("../app/dialogs", () => ({ confirmDialog: vi.fn(), textDialog: vi.fn() }));

const PERSONAL: UsableTeam = { id: 1, label: "Personal", name: "Personal", manages: true, personal: true };
const FAMILY: UsableTeam = { id: 5, label: "Family · Everyone", name: "Everyone", manages: true, personal: false };

/** The menu of `chat`, and the bodies of the PATCHes it sends. */
function show(chat: Session) {
  const { fetch } = stubFetch(() => ok(chat));
  const shell = shellState({ teams: { status: "ready", data: [PERSONAL, FAMILY] } });
  render(
    <InShell value={shell}>
      <ChatMenu chat={chat} all={[chat]} />
    </InShell>,
  );
  return () =>
    fetch.mock.calls
      .filter(([, init]) => init?.method === "PATCH")
      .map(([, init]) => JSON.parse(String(init?.body)) as Record<string, unknown>);
}

const item = (name: string) => screen.queryByRole("button", { name, hidden: true });
const click = (name: string) => fireEvent.click(screen.getByRole("button", { name, hidden: true }));

beforeEach(() => {
  vi.mocked(confirmDialog).mockReset();
  // happy-dom has no popovers.
  HTMLElement.prototype.showPopover = () => {};
  HTMLElement.prototype.hidePopover = () => {};
});

test("a chat in a team is shared once its owner agrees to what it shows", async () => {
  const patches = show(session({ team_id: FAMILY.id }));
  vi.mocked(confirmDialog).mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  click("Share with Everyone");
  await settle();
  expect(patches()).toEqual([]);
  click("Share with Everyone");
  await settle();
  expect(vi.mocked(confirmDialog).mock.calls[0]?.[0]).toEqual({
    message: shareQuestion(session(), "Everyone"),
    action: "Share",
  });
  expect(patches()).toEqual([expect.objectContaining({ shared: true })]);
});

test("a shared chat stops being shared without asking", async () => {
  const patches = show(session({ team_id: FAMILY.id, shared: true }));
  click("Stop sharing");
  await settle();
  expect(confirmDialog).not.toHaveBeenCalled();
  expect(patches()).toEqual([expect.objectContaining({ shared: false })]);
});

test("a chat in the personal team, and a hire, have nothing to share", () => {
  show(session({ team_id: PERSONAL.id }));
  show(session({ id: 8, team_id: FAMILY.id, parent_id: 7, role: "worker" }));
  expect(item("Share with Personal")).toBeNull();
  expect(item("Share with Everyone")).toBeNull();
});
