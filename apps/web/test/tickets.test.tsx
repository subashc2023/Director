// Tests for the Agents page's tickets (app/tickets-section.tsx) and a message's Save as ticket.
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { Route, Routes } from "react-router";
import { expect, test } from "vitest";
import type { Machine } from "../app/bindings/Machine";
import type { Ticket } from "../app/bindings/Ticket";
import { type MessageActions, type UserEntry, UserMessage } from "../app/message-actions";
import { TicketsSection } from "../app/tickets-section";
import type { UsableTeam } from "../app/teams";
import { ok, stubFetch } from "./support/fetch";
import { InShell, shellState, userEntry } from "./support/shell";

const AT = "2026-12-09T10:00:00Z";
const OWN: UsableTeam = { id: 1, label: "Personal", name: "Personal", manages: true, personal: true };

const GPU: Machine = {
  id: 4,
  name: "the 4090",
  os: "linux",
  online: true,
  offers_models: false,
  shares: [],
  lock: { state: "off" },
  model_teams: [],
  mcp: [],
  harnesses: [],
  program: null,
  hardware: null,
  free: true,
  not_free: null,
  about: "",
  last_seen_at: AT,
  created_at: AT,
};

function ticket(overrides: Partial<Ticket>): Ticket {
  return {
    id: 1,
    team_id: 1,
    title: "A ticket",
    spec: { text: "Do it." },
    priority: "soon",
    gpu_gb: null,
    added_by: null,
    state: "waiting",
    needs_you: false,
    session_id: null,
    result: null,
    created_at: AT,
    started_at: null,
    ended_at: null,
    ...overrides,
  };
}

const TICKETS: Ticket[] = [
  ticket({ id: 1, title: "Re-run the benchmark", priority: "now", spec: { text: "Run it.", machine_id: 4 } }),
  ticket({ id: 2, title: "Fix the flaky test", state: "running", needs_you: true, session_id: 30, added_by: 12 }),
  ticket({ id: 3, title: "Tidy the docs", state: "done", session_id: 31, result: "Tidied.", ended_at: AT }),
];

function shown() {
  const shell = shellState({
    machines: { status: "ready", data: { this_computer: false, machines: [GPU], downloads: [] } },
  });
  return render(
    <InShell value={shell}>
      <TicketsSection tick={0} />
    </InShell>,
  );
}

test("tickets list with their priority, state, machine, who added them and their chat", async () => {
  const { paths } = stubFetch(() => ok(TICKETS));
  shown();

  const waiting = await screen.findByRole("listitem", { name: "Re-run the benchmark" });
  expect(waiting.textContent).toContain("Waiting");
  expect(waiting.textContent).toContain("Now · the 4090");
  const running = screen.getByRole("listitem", { name: "Fix the flaky test" });
  expect(running.textContent).toContain("Needs you");
  expect(running.textContent).toContain("by an agent");
  expect(screen.getAllByRole("link", { name: "Open chat" }).map((link) => link.getAttribute("href"))).toEqual([
    "/chat/30",
    "/chat/31",
  ]);
  expect(screen.getByRole("listitem", { name: "Tidy the docs" }).textContent).toContain("Tidied.");
  // Only a waiting ticket can be dropped.
  expect(screen.getAllByRole("button", { name: "Drop" })).toHaveLength(1);
  expect(paths()).toEqual(["/tickets"]);
});

test("Drop deletes a waiting ticket and reads the list again", async () => {
  const sent: { path: string; method: string }[] = [];
  const { paths } = stubFetch((path, init) => {
    if (init?.method) sent.push({ path, method: init.method });
    return init?.method === "DELETE" ? ({ ok: true, status: 204, headers: new Headers() } as Response) : ok(TICKETS);
  });
  shown();

  fireEvent.click(await screen.findByRole("button", { name: "Drop" }));
  await waitFor(() => expect(paths()).toEqual(["/tickets", "/tickets/1", "/tickets"]));
  expect(sent).toEqual([{ path: "/tickets/1", method: "DELETE" }]);
});

test("Save as ticket on a message opens the form with its text as the brief", async () => {
  stubFetch(() => ok([]));
  const text = "Re-run the benchmark\nOn the 4090, and compare.";
  const entry = userEntry(3, text) as UserEntry;
  const actions: MessageActions = {
    resendBlocked: null,
    switchBlocked: null,
    showVersion: () => {},
    sendVersion: async () => true,
  };
  render(
    <InShell value={shellState()} at="/chat/7">
      <Routes>
        <Route path="/chat/7" element={<UserMessage sessionId={7} entry={entry} actions={actions} />} />
        <Route path="/agents" element={<TicketsSection tick={0} />} />
      </Routes>
    </InShell>,
  );

  fireEvent.click(screen.getByRole("button", { name: "Save as ticket" }));
  const form = await screen.findByRole("form", { name: "New ticket" });
  expect(within(form).getByLabelText<HTMLInputElement>("Title").value).toBe("Re-run the benchmark");
  expect(within(form).getByLabelText<HTMLTextAreaElement>("Brief").value).toBe(text);
});

test("Add ticket sends the title, priority, GPU, team and brief, and reads the list again", async () => {
  const sent: { path: string; method: string; body: unknown }[] = [];
  const { paths } = stubFetch((path, init) => {
    if (init?.method) sent.push({ path, method: init.method, body: JSON.parse(String(init.body)) });
    return init?.method === "POST" ? ok(TICKETS[0]) : ok([]);
  });
  render(
    <InShell value={shellState({ teams: { status: "ready", data: [OWN] } })}>
      <TicketsSection tick={0} />
    </InShell>,
  );

  fireEvent.click(await screen.findByRole("button", { name: "Add ticket" }));
  fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Re-run the benchmark" } });
  fireEvent.change(screen.getByLabelText("Brief"), { target: { value: "Run it again." } });
  fireEvent.click(screen.getByRole("radio", { name: "Now" }));
  fireEvent.change(screen.getByLabelText(/GPU/), { target: { value: "2000" } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  expect((await screen.findByRole("alert")).textContent).toBe("GPU is whole GB, 1 to 1,024.");
  fireEvent.change(screen.getByLabelText(/GPU/), { target: { value: "24" } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));

  // Added, the form closes and the list reads again.
  await screen.findByRole("button", { name: "Add ticket" });
  await waitFor(() => expect(paths()).toEqual(["/tickets", "/tickets", "/tickets"]));
  expect(sent).toEqual([
    {
      path: "/tickets",
      method: "POST",
      body: {
        title: "Re-run the benchmark",
        priority: "now",
        gpu_gb: 24,
        team_id: 1,
        spec: {
          text: "Run it again.",
          provider: null,
          model: null,
          model_machine_id: null,
          effort: null,
          max_output_tokens: null,
          folders: [],
          machine_id: null,
        },
      },
    },
  ]);
});
