import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Session } from "../app/bindings/Session";
import { useSessions } from "../app/sessions-stream";
import { FakeEventSource, fakeEventSource, latest, openStreams } from "./support/event-source";
import { deferred, failed, ok, stubFetch } from "./support/fetch";
import { fakeTimers, settle } from "./support/time";

const chat = (id: number, title: string) => ({ id, title }) as Session;

beforeEach(fakeEventSource);

test("a sessions event shows the list", () => {
  const { result } = renderHook(() => useSessions());
  expect(result.current[0]).toEqual({ status: "loading" });
  expect(latest().url).toBe("/api/sessions/events");
  latest().send("sessions", [chat(1, "One")]);
  expect(result.current[0]).toEqual({ status: "ready", data: [chat(1, "One")] });
});

test("a drop is left to the browser, which reconnects by itself", () => {
  const { paths } = stubFetch(() => ok([]));
  renderHook(() => useSessions());
  latest().drop();
  expect(paths()).toEqual([]);
  expect(FakeEventSource.instances).toHaveLength(1);
});

test("a refused stream reads the list, and a new stream opens a second later", async () => {
  fakeTimers();
  const { paths } = stubFetch(() => ok([chat(2, "Two")]));
  const { result } = renderHook(() => useSessions());
  await latest().refuse();
  expect(paths()).toEqual(["/sessions", "/sessions/shared"]);
  expect(result.current[0]).toEqual({ status: "ready", data: [chat(2, "Two")] });
  act(() => vi.advanceTimersByTime(999));
  expect(FakeEventSource.instances).toHaveLength(1);
  act(() => vi.advanceTimersByTime(1));
  expect(FakeEventSource.instances).toHaveLength(2);
  expect(openStreams()).toEqual([latest()]);
});

test("a failed read shows why, and the stream is still tried again", async () => {
  fakeTimers();
  stubFetch(() => failed(502, "directord is down"));
  const { result } = renderHook(() => useSessions());
  await latest().refuse();
  expect(result.current[0]).toEqual({ status: "error", message: "directord is down" });
  act(() => vi.advanceTimersByTime(1000));
  expect(FakeEventSource.instances).toHaveLength(2);
});

test("refresh's answer is dropped when the stream sent a list after it was asked", async () => {
  const answer = deferred<Response>();
  stubFetch(() => answer.promise);
  const { result } = renderHook(() => useSessions());
  act(() => result.current[1]());
  latest().send("sessions", [chat(3, "Newer")]);
  answer.resolve(ok([chat(4, "Older")]));
  await settle();
  expect(result.current[0]).toEqual({ status: "ready", data: [chat(3, "Newer")] });
});

test("refresh shows its answer when the stream sent nothing since", async () => {
  stubFetch(() => ok([chat(5, "Read")]));
  const { result } = renderHook(() => useSessions());
  latest().send("sessions", [chat(4, "Streamed")]);
  act(() => result.current[1]());
  await settle();
  expect(result.current[0]).toEqual({ status: "ready", data: [chat(5, "Read")] });
});

test("unmounting closes the stream and stops the retry", async () => {
  fakeTimers();
  stubFetch(() => ok([]));
  const { unmount } = renderHook(() => useSessions());
  await latest().refuse();
  unmount();
  act(() => vi.advanceTimersByTime(1000));
  expect(FakeEventSource.instances).toHaveLength(1);

  const again = renderHook(() => useSessions());
  again.unmount();
  expect(latest().closed).toBe(true);
});

test("a shared event shows the chats shared with you", () => {
  const { result } = renderHook(() => useSessions());
  expect(result.current[2]).toEqual({ status: "loading" });
  latest().send("shared", [chat(9, "Theirs")]);
  expect(result.current[2]).toEqual({ status: "ready", data: [chat(9, "Theirs")] });
  expect(result.current[0]).toEqual({ status: "loading" });
});
