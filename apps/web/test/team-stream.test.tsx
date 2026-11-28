import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Team } from "../app/bindings/Team";
import { type TeamState, type TeamWindow, useTeam } from "../app/team-stream";
import { FakeEventSource, fakeEventSource, latest } from "./support/event-source";
import { failed, ok, stubFetch } from "./support/fetch";
import { fakeTimers } from "./support/time";

/** A team of tree `root` whose events are just ids: what the merge looks at. */
const team = (root: number, events: number[]) =>
  ({
    root,
    window_start: "2026-11-28T10:00:00Z",
    events: events.map((id) => ({ id })),
    left_out: 0,
    now: "2026-11-28T10:05:00Z",
  }) as unknown as Team;
const ids = (state: TeamState | null) => state?.team.events.map((event) => (event as unknown as { id: number }).id);

beforeEach(fakeEventSource);

test("the first event of each connection is whole, and the next ones are appended", () => {
  const { result } = renderHook(() => useTeam(1, "run"));
  const source = latest();
  expect(source.url).toBe("/api/sessions/1/team/events?window=run");
  source.open();
  source.send("team", team(1, [1, 2]));
  source.send("team", team(1, [3]));
  expect(ids(result.current[0])).toEqual([1, 2, 3]);

  // EventSource reconnects by itself, and the daemon starts the new connection whole.
  source.drop();
  source.open();
  source.send("team", team(1, [2, 3, 4]));
  expect(ids(result.current[0])).toEqual([2, 3, 4]);
});

test("nothing opens for no chat", () => {
  const { result } = renderHook(() => useTeam(null, "run"));
  expect(FakeEventSource.instances).toHaveLength(0);
  expect(result.current).toEqual([null, null]);
});

test("another tree's team shows as none, and its stream closes", () => {
  const { result, rerender } = renderHook(({ session, window }) => useTeam(session, window), {
    initialProps: { session: 1, window: "run" as TeamWindow },
  });
  const first = latest();
  first.send("team", team(1, [1]));
  rerender({ session: 2, window: "run" });
  expect(result.current[0]).toBeNull();
  expect(first.closed).toBe(true);
  expect(latest().url).toBe("/api/sessions/2/team/events?window=run");
  latest().send("team", team(2, [5]));
  expect(ids(result.current[0])).toEqual([5]);

  rerender({ session: 2, window: "all" });
  expect(latest().url).toBe("/api/sessions/2/team/events?window=all");
});

test("a refused stream reads the team, and a new stream opens a second later", async () => {
  fakeTimers();
  const { paths } = stubFetch(() => ok(team(1, [7])));
  const { result } = renderHook(() => useTeam(1, "all"));
  await latest().refuse();
  expect(paths()).toEqual(["/sessions/1/team?window=all"]);
  expect(ids(result.current[0])).toEqual([7]);
  act(() => vi.advanceTimersByTime(999));
  expect(FakeEventSource.instances).toHaveLength(1);
  act(() => vi.advanceTimersByTime(1));
  expect(FakeEventSource.instances).toHaveLength(2);
});

test("a failed read keeps the team shown and says why, until the next team", async () => {
  fakeTimers();
  stubFetch(() => failed(502, "directord is down"));
  const { result } = renderHook(() => useTeam(1, "run"));
  latest().send("team", team(1, [1]));
  await latest().refuse();
  expect(ids(result.current[0])).toEqual([1]);
  expect(result.current[1]).toBe("directord is down");
  act(() => vi.advanceTimersByTime(1000));
  latest().send("team", team(1, [1, 2]));
  expect(result.current[1]).toBeNull();
});
