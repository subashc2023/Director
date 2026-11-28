import { act, render, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Org } from "../app/bindings/Org";
import type { User } from "../app/bindings/User";
import {
  type ChatView,
  ShellProvider,
  useCatalogs,
  useChatList,
  useOpenChat,
  usePage,
} from "../app/shell-state";
import { fakeEventSource } from "./support/event-source";
import { ok, stubFetch } from "./support/fetch";
import { session } from "./support/shell";
import { settle } from "./support/time";

const me: User = { id: 1, email: "me@example.test", name: "Me", created_at: "2026-11-28T10:00:00Z" };
/** A personal org whose team is 1, and another org whose team 2 the account is in. */
const orgs = [
  { id: 1, name: "Me", personal: true, role: "owner", members: [], teams: [{ id: 1, name: "Personal", members: [1] }] },
  { id: 2, name: "Acme", personal: false, role: "member", members: [], teams: [{ id: 2, name: "Ops", members: [1] }] },
] as unknown as Org[];

/** What each catalog's read answers: enough for the shell to build on. */
function answer(path: string) {
  if (path === "/orgs") return ok(orgs);
  if (path === "/machines") return ok({ this_computer: true, machines: [] });
  if (path === "/director") return ok({ hidden_toolsets: [], tool_policies: {} });
  if (path === "/models/visibility") return ok({ rules: [] });
  if (path === "/models/pins") return ok({ pins: [] });
  return ok([]);
}

/** A chat view with only what the shell reads from it. */
const view = (fields: Partial<ChatView>) => ({ session: null, teamId: null, running: false, lastEntryId: 0, ...fields }) as ChatView;

let shell: { setView: ReturnType<typeof useOpenChat>["setView"]; refreshSessions: () => void };
function Probe() {
  const { setView } = useOpenChat();
  const { refreshSessions } = useChatList();
  shell = { setView, refreshSessions };
  return null;
}

async function mount() {
  render(
    <ShellProvider user={me} limited={false}>
      <Probe />
    </ShellProvider>,
  );
  await settle();
}

beforeEach(() => {
  fakeEventSource();
});

test("the providers load for the open chat's team, and the personal team's with none open", async () => {
  const { paths } = stubFetch(answer);
  await mount();
  expect(paths()).toContain("/providers?team=1");
  act(() => shell.setView(view({ teamId: 2 })));
  await settle();
  expect(paths()).toContain("/providers?team=2");
  expect(paths().filter((path) => path.startsWith("/teams/"))).toEqual(["/teams/1/machines", "/teams/2/machines"]);
});

test("the open chat's context numbers load again when a new entry arrives", async () => {
  const { paths } = stubFetch(answer);
  await mount();
  const reads = () => paths().filter((path) => path === "/sessions/7/context").length;
  expect(reads()).toBe(0);
  act(() => shell.setView(view({ session: session(), teamId: 1, lastEntryId: 3 })));
  await settle();
  expect(reads()).toBe(1);
  act(() => shell.setView(view({ session: session(), teamId: 1, lastEntryId: 4 })));
  await settle();
  expect(reads()).toBe(2);
});

test("refreshSessions reads the chat list", async () => {
  const { paths } = stubFetch(answer);
  await mount();
  expect(paths()).not.toContain("/sessions");
  act(() => shell.refreshSessions());
  await settle();
  expect(paths()).toContain("/sessions");
});

test("each of the shell's hooks throws outside the provider", () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  expect(() => renderHook(() => useOpenChat())).toThrow("useOpenChat outside <ShellProvider>");
  expect(() => renderHook(() => useChatList())).toThrow("useChatList outside <ShellProvider>");
  expect(() => renderHook(() => useCatalogs())).toThrow("useCatalogs outside <ShellProvider>");
  expect(() => renderHook(() => usePage())).toThrow("usePage outside <ShellProvider>");
});

const renders = { list: 0, chat: 0 };
function ListOnly() {
  useChatList();
  renders.list += 1;
  return null;
}
function ChatOnly() {
  useOpenChat();
  renders.chat += 1;
  return null;
}

test("a component that reads only the chat list doesn't render again when the open chat changes", async () => {
  stubFetch(answer);
  render(
    <ShellProvider user={me} limited={false}>
      <Probe />
      <ListOnly />
      <ChatOnly />
    </ShellProvider>,
  );
  await settle();
  const before = { ...renders };
  act(() => shell.setView(view({ teamId: 1, lastEntryId: 5 })));
  act(() => shell.setView(view({ teamId: 1, lastEntryId: 6 })));
  await settle();
  expect(renders.list).toBe(before.list);
  expect(renders.chat).toBe(before.chat + 2);
});
