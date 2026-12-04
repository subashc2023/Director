import { act, fireEvent, render, screen } from "@testing-library/react";
import { Route, Routes } from "react-router";
import { beforeEach, expect, test, vi } from "vitest";
import type { HeldAsk } from "../app/bindings/HeldAsk";
import type { KeySource } from "../app/bindings/KeySource";
import type { LiveUpdate } from "../app/bindings/LiveUpdate";
import type { NewSession } from "../app/bindings/NewSession";
import type { ProviderInfo } from "../app/bindings/ProviderInfo";
import type { SessionState } from "../app/bindings/SessionState";
import { Conversation } from "../app/conversation";
import type { ShellState } from "../app/shell-state";
import { FakeEventSource, fakeEventSource, latest } from "./support/event-source";
import { ok, stubFetch } from "./support/fetch";
import { InShell, reply, session, sessionState, shellState, stubLayout, userEntry } from "./support/shell";
import { fakeTimers, settle } from "./support/time";

const running = session({ running: true });
const asked = sessionState(running, [userEntry(1, "Hi")]);

function live(text: string, more: Partial<LiveUpdate> = {}): LiveUpdate {
  return { call: 1, reset: false, thinking: "", text, entry: null, waiting: false, ...more };
}

function show(initial: SessionState | null, shell = shellState()) {
  return render(
    <InShell value={shell}>
      <Conversation initial={initial} inTeam={false} />
    </InShell>,
  );
}

const transcript = () => screen.getByRole("log", { name: "Conversation" });

beforeEach(() => {
  fakeEventSource();
  stubLayout();
  stubFetch(() => ok([]));
});

test("a running chat follows its events from the newest entry, and a state adds entries", () => {
  show(asked);
  expect(latest().url).toBe("/api/sessions/7/events?after=1");
  latest().send("state", sessionState(running, [userEntry(1, "Hi"), reply(2, "Hello there")]));
  expect(transcript().textContent).toContain("Hello there");
});

test("live events stream the reply, and a reset starts it over", () => {
  show(asked);
  latest().send("live", live("Hel"));
  latest().send("live", live("lo"));
  expect(transcript().textContent).toContain("Hello");
  latest().send("live", live("Bye", { reset: true }));
  expect(transcript().textContent).toContain("Bye");
  expect(transcript().textContent).not.toContain("Hello");
});

test("the streamed copy goes once its stored reply is among the entries", () => {
  show(asked);
  latest().send("live", live("Streamed", { entry: 2 }));
  expect(transcript().textContent).toContain("Streamed");
  latest().send("state", sessionState(running, [userEntry(1, "Hi"), reply(2, "Stored")]));
  expect(transcript().textContent).toContain("Stored");
  expect(transcript().textContent).not.toContain("Streamed");
});

test("a state that isn't running closes the stream and refreshes the chat list", () => {
  const refreshSessions = vi.fn();
  show(asked, shellState({ refreshSessions }));
  const source = latest();
  source.send("state", sessionState(session({ running: false }), [userEntry(1, "Hi"), reply(2, "Done")]));
  expect(source.closed).toBe(true);
  expect(FakeEventSource.instances).toHaveLength(1);
  expect(refreshSessions).toHaveBeenCalledOnce();
});

test("a drop says the connection was lost until the next event; a renew's drop says nothing", () => {
  show(asked);
  const source = latest();
  source.drop();
  expect(screen.getByRole("alert").textContent).toBe("Lost touch with directord, retrying: the connection dropped");
  source.open();
  source.send("live", live("Back"));
  expect(screen.queryByRole("alert")).toBeNull();

  source.send("renew");
  source.drop();
  expect(screen.queryByRole("alert")).toBeNull();
  // The renew counts once: the next drop is a drop.
  source.drop();
  expect(screen.queryByRole("alert")).not.toBeNull();
});

test("a refusal reads the session, and a new stream opens a second later from the newest entry", async () => {
  fakeTimers();
  const { paths } = stubFetch(() => ok(sessionState(running, [userEntry(1, "Hi"), reply(2, "Read")])));
  show(asked);
  await latest().refuse();
  expect(paths()).toContain("/sessions/7?after=1");
  expect(transcript().textContent).toContain("Read");
  act(() => vi.advanceTimersByTime(999));
  expect(FakeEventSource.instances).toHaveLength(1);
  act(() => vi.advanceTimersByTime(1));
  expect(FakeEventSource.instances).toHaveLength(2);
  expect(latest().url).toBe("/api/sessions/7/events?after=2");
});

test("an idle chat and a draft open no stream", () => {
  const { unmount } = show(sessionState(session(), [userEntry(1, "Hi"), reply(2, "Hello")]));
  expect(FakeEventSource.instances).toHaveLength(0);
  unmount();
  show(null);
  expect(FakeEventSource.instances).toHaveLength(0);
});

test("unmounting closes the stream", () => {
  const { unmount } = show(asked);
  unmount();
  expect(latest().closed).toBe(true);
});

test("the rail shows a long message's label once it comes, and a short one's own words", () => {
  const long = `${"Please look into why the nightly backup failed ".repeat(3)}and fix it`;
  const entries = [userEntry(1, "Hi"), reply(2, "Hello"), userEntry(3, long), reply(4, "On it")];
  show(sessionState(running, entries));
  const lines = () =>
    screen.getAllByRole("button", { name: /^Message \d/ }).map((line) => line.getAttribute("aria-label"));
  expect(lines()).toEqual(["Message 1: Hi", `Message 2: ${long.slice(0, 120).trimEnd()}…`]);

  latest().send("state", sessionState(running, [], { 3: "Nightly backup failure" }));
  expect(lines()).toEqual(["Message 1: Hi", "Message 2: Nightly backup failure"]);
});

test("the rail waits for a second message of yours", () => {
  show(sessionState(running, [userEntry(1, "Hi"), reply(2, "Hello")]));
  expect(screen.queryAllByRole("button", { name: /^Message \d/ })).toEqual([]);

  latest().send("state", sessionState(running, [userEntry(3, "And then?")]));
  expect(screen.getAllByRole("button", { name: /^Message \d/ })).toHaveLength(2);
});

/** Gives the chat's scroll area a layout: jsdom has none. `height` may change as entries go in. */
function layOut(container: HTMLElement, height: () => number, shown = 500) {
  const area = container.querySelector<HTMLElement>(".chat-scroll")!;
  Object.defineProperty(area, "scrollHeight", { configurable: true, get: height });
  Object.defineProperty(area, "clientHeight", { configurable: true, value: shown });
  return {
    area,
    /** Scrolls to `top`, as the reader would. */
    scrollTo(top: number) {
      area.scrollTop = top;
      fireEvent.scroll(area);
    },
  };
}

test("a streaming reply keeps the end in view only while it is: scrolled up, the page stays put", () => {
  const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");
  const { container } = show(asked);
  const { scrollTo } = layOut(container, () => 2000);
  scrollTo(400);
  scrolled.mockClear();
  latest().send("live", live("Hel"));
  latest().send("state", sessionState(running, [userEntry(1, "Hi"), reply(2, "Hello")]));
  expect(scrolled).not.toHaveBeenCalled();

  // Back at the end (within a few pixels), it follows again.
  scrollTo(1480);
  latest().send("live", live("More"));
  expect(scrolled).toHaveBeenCalled();
});

test("Show older puts the page above in front, keeping the place, until there is none", async () => {
  const { paths } = stubFetch(() => ok(sessionState(session(), [userEntry(3, "Older"), reply(4, "Older reply")])));
  const { container } = show({ ...sessionState(session(), [userEntry(5, "Newest")]), has_older: true });
  const { area, scrollTo } = layOut(container, () => (transcript().textContent!.includes("Older") ? 1600 : 1000));
  scrollTo(0);
  fireEvent.click(screen.getByRole("button", { name: "Show older" }));
  await settle();
  expect(paths()).toContain("/sessions/7?before=5");
  expect(transcript().textContent).toMatch(/Older.*Older reply.*Newest/);
  // What was at the top is where it was: 600 pixels came in above it.
  expect(area.scrollTop).toBe(600);
  expect(screen.queryByRole("button", { name: "Show older" })).toBeNull();
});

/** A provider as `/providers` lists it: ready unless its key is `missing`. */
function provider(id: string, key: KeySource | null): ProviderInfo {
  const slot = `${id.toUpperCase()}_API_KEY`;
  return {
    id,
    label: id,
    base_url: `https://${id}.test`,
    inference_key: key === null ? null : slot,
    pricing: "estimated",
    keys:
      key === null
        ? []
        : [{ name: slot, label: "API key", used_for: "Model calls", source: key, last4: null, in_environment: false }],
  };
}

/** Sends `text` from a draft shown with `shell`, and returns the new chat's request body. */
async function sendFromDraft(shell: ShellState, text: string): Promise<NewSession> {
  const { fetch } = stubFetch((path) =>
    ok(path === "/sessions" ? { session: session({ id: 9 }), entry: userEntry(10, text) } : []),
  );
  show(null, shell);
  const box = screen.getByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: text } });
  const form = box.closest("form");
  if (form === null) throw new Error("The message box has no form");
  fireEvent.submit(form);
  await settle();
  const sent = fetch.mock.calls.find(([input, init]) => String(input) === "/api/sessions" && init?.method === "POST");
  return JSON.parse(String(sent?.[1]?.body));
}

const DEFAULTS = { status: "ready", data: { provider: "openrouter", model: "anthropic/claude-haiku-5.5" } } as const;

test("a draft starts on the model of the chat you started and used last, and sends it", async () => {
  const yours = session({
    id: 3,
    provider: "ollama",
    model: "qwen3",
    effort: "high",
    max_output_tokens: 4096,
    updated_at: "2026-11-30T09:00:00Z",
  });
  // Newer, but a hire's and a schedule's run: their models were picked for them.
  const hire = session({ id: 4, parent_id: 3, model: "claude-opus-5-5", updated_at: "2026-11-30T10:00:00Z" });
  const run = session({ id: 5, schedule_id: 1, model: "claude-opus-5-5", updated_at: "2026-11-30T11:00:00Z" });
  const body = await sendFromDraft(
    shellState({
      sessions: { status: "ready", data: [hire, run, yours] },
      defaults: DEFAULTS,
      providers: { status: "ready", data: [provider("ollama", null), provider("anthropic", "saved")] },
    }),
    "Go",
  );
  expect(body).toMatchObject({ provider: "ollama", model: "qwen3", effort: "high", max_output_tokens: 4096 });
});

test("a draft starts on the daemon's default when the last chat's provider can't run now", async () => {
  const yours = session({ id: 3, provider: "anthropic", model: "claude-opus-5-5" });
  const body = await sendFromDraft(
    shellState({
      sessions: { status: "ready", data: [yours] },
      defaults: DEFAULTS,
      providers: { status: "ready", data: [provider("anthropic", "missing"), provider("openrouter", "saved")] },
    }),
    "Go",
  );
  expect(body).toMatchObject({ provider: null, model: null, effort: null });
});

test("a chat shared with you is read only: who shared it in place of the composer, and only Copy", () => {
  const call = { ...reply(2, "Running it"), tool_calls: [{ id: "c1", name: "shell_run", arguments: "{}" }] };
  const theirs = session({ shared_by: "Ann", awaiting_approval: "c1" });
  show(sessionState(theirs, [userEntry(1, "Deploy it"), call]));
  expect(screen.getByRole("note").textContent).toBe("Shared by Ann");
  expect(screen.queryByRole("textbox")).toBeNull();
  for (const name of ["Edit", "Retry", "Allow", "Deny"]) expect(screen.queryByRole("button", { name })).toBeNull();
  expect(screen.getAllByRole("button", { name: /copy/i }).length).toBeGreaterThan(0);
});

test("your own chat waiting on a call offers Allow, and Edit and Retry", () => {
  const call = { ...reply(2, "Running it"), tool_calls: [{ id: "c1", name: "shell_run", arguments: "{}" }] };
  show(sessionState(session({ awaiting_approval: "c1" }), [userEntry(1, "Deploy it"), call]));
  for (const name of ["Edit", "Retry", "Allow"]) expect(screen.getByRole("button", { name })).toBeTruthy();
});

test("Continue in my chat opens a draft of your own with the shared chat attached", async () => {
  const theirs = session({ shared_by: "Ann", title: "Trip" });
  const shown = sessionState(theirs, [userEntry(1, "Plan it"), reply(2, "Saturday at 9")]);
  render(
    <InShell value={shellState()} at="/chat/7">
      <Routes>
        {/* Keyed, as the app's two routes are two components. */}
        <Route path="/chat/7" element={<Conversation key="shared" initial={shown} inTeam={false} />} />
        <Route path="/chat" element={<Conversation key="draft" initial={null} inTeam={false} />} />
      </Routes>
    </InShell>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Continue in my chat" }));
  expect(await screen.findByText("Trip.md")).toBeTruthy();
});

test("an ask you hold from an agent below shows in the chat, and Allow answers it there", async () => {
  const buyer = session({ id: 9, parent_id: 7, role: "worker", title: "Buyer", awaiting_approval: "c1" });
  const ask: HeldAsk = {
    session: 9,
    title: "Buyer",
    role: "worker",
    call_id: "c1",
    tool: "shell_run",
    arguments: '{"command":"buy example.com"}',
    review: null,
    notes: [],
  };
  const refreshSessions = vi.fn();
  const { paths } = stubFetch((path) => (path === "/agents" ? ok({ board: { agents: [] }, asks: [ask] }) : ok(null)));
  show(
    sessionState(session(), [userEntry(1, "Buy the domain")]),
    shellState({ sessions: { status: "ready", data: [session(), buyer] }, refreshSessions }),
  );
  await settle();
  expect(transcript().textContent).toContain("buy example.com");
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await settle();
  expect(paths()).toContain("/sessions/9/decision");
  expect(refreshSessions).toHaveBeenCalled();
});
