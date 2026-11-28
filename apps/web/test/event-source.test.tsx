import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { type StreamHandlers, useEventSource } from "../app/event-source";
import { FakeEventSource, fakeEventSource, latest } from "./support/event-source";
import { deferred } from "./support/fetch";
import { fakeTimers, settle } from "./support/time";

beforeEach(fakeEventSource);

function follow(url: string | null, handlers: StreamHandlers<string>) {
  return renderHook(({ url, handlers }) => useEventSource(url, handlers), { initialProps: { url, handlers } });
}

test("each named event goes to its handler", () => {
  const got: string[] = [];
  follow("/api/things/events", { events: { a: (data) => got.push(`a ${data}`), b: (data) => got.push(`b ${data}`) } });
  expect(latest().url).toBe("/api/things/events");
  latest().send("b", "2");
  latest().send("a", "1");
  latest().send("other", "3");
  expect(got).toEqual(["b 2", "a 1"]);
});

test("no URL opens nothing, a new one replaces the stream, and unmounting closes it", () => {
  const { rerender, unmount } = follow(null, { events: {} });
  expect(FakeEventSource.instances).toHaveLength(0);
  rerender({ url: "/api/one", handlers: { events: {} } });
  const one = latest();
  rerender({ url: "/api/two", handlers: { events: {} } });
  expect(one.closed).toBe(true);
  expect(latest().url).toBe("/api/two");
  unmount();
  expect(latest().closed).toBe(true);
});

test("a new handler is used without reopening the stream", () => {
  const got: string[] = [];
  const { rerender } = follow("/api/one", { events: { a: () => got.push("old") } });
  rerender({ url: "/api/one", handlers: { events: { a: () => got.push("new") } } });
  latest().send("a");
  expect(got).toEqual(["new"]);
  expect(FakeEventSource.instances).toHaveLength(1);
});

test("the query is read at each open and added to the URL", async () => {
  fakeTimers();
  let after = 1;
  follow("/api/s/events", {
    events: {},
    query: () => `after=${after}`,
    refused: { read: async () => "", onRead: () => {}, onFailed: () => {} },
  });
  expect(latest().url).toBe("/api/s/events?after=1");
  after = 5;
  await latest().refuse();
  act(() => vi.advanceTimersByTime(1000));
  expect(latest().url).toBe("/api/s/events?after=5");
});

test("onOpen hears each connection; onDrop hears a drop but not a renew's", () => {
  const heard: string[] = [];
  follow("/api/one", { events: {}, onOpen: () => heard.push("open"), onDrop: () => heard.push("drop") });
  latest().open();
  latest().drop();
  latest().open();
  latest().send("renew");
  latest().drop();
  latest().open();
  latest().drop();
  expect(heard).toEqual(["open", "drop", "open", "open", "drop"]);
  expect(FakeEventSource.instances).toHaveLength(1);
});

test("a handler can close the stream", () => {
  follow("/api/one", { events: { done: (_, close) => close() } });
  latest().send("done");
  expect(latest().closed).toBe(true);
});

test("a refusal with a read gives its answer, or why it failed, and opens a new stream a second later", async () => {
  fakeTimers();
  const heard: string[] = [];
  let answer: Promise<string> = Promise.resolve("read");
  follow("/api/one", {
    events: {},
    refused: {
      read: () => answer,
      onRead: (value) => heard.push(value),
      onFailed: (cause) => heard.push(String(cause)),
    },
  });
  await latest().refuse();
  expect(heard).toEqual(["read"]);
  act(() => vi.advanceTimersByTime(999));
  expect(FakeEventSource.instances).toHaveLength(1);
  act(() => vi.advanceTimersByTime(1));
  expect(FakeEventSource.instances).toHaveLength(2);

  answer = Promise.reject(new Error("down"));
  await latest().refuse();
  expect(heard).toEqual(["read", "Error: down"]);
  act(() => vi.advanceTimersByTime(1000));
  expect(FakeEventSource.instances).toHaveLength(3);
});

test("a refusal without a read stays closed", async () => {
  fakeTimers();
  follow("/api/one", { events: {} });
  await latest().refuse();
  act(() => vi.advanceTimersByTime(5000));
  expect(FakeEventSource.instances).toHaveLength(1);
});

test("a read that answers after the URL changed is dropped, and opens nothing", async () => {
  fakeTimers();
  const answer = deferred<string>();
  const heard: string[] = [];
  const handlers: StreamHandlers<string> = {
    events: {},
    refused: { read: () => answer.promise, onRead: (value) => heard.push(value), onFailed: () => {} },
  };
  const { rerender } = follow("/api/one", handlers);
  await latest().refuse();
  rerender({ url: "/api/two", handlers });
  answer.resolve("late");
  await settle();
  act(() => vi.advanceTimersByTime(1000));
  expect(heard).toEqual([]);
  expect(FakeEventSource.instances.map((source) => source.url)).toEqual(["/api/one", "/api/two"]);
});
