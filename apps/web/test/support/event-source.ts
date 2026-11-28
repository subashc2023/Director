import { act } from "@testing-library/react";
import { vi } from "vitest";
import { settle } from "./time";

type Listener = (event: MessageEvent<string>) => void;

/**
 * The browser's EventSource as the app reads it, driven by the test: `open`, `send` a named
 * event, `drop` (readyState CONNECTING, as a browser leaves it while it reconnects by itself) and
 * `refuse` (CLOSED, as after a 401 or a proxy's 502: the browser gives up). Each step runs inside
 * `act`, so React has rendered by the time it returns. Every stream opened is in `instances`.
 */
export class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];

  readonly url: string;
  readyState: number = FakeEventSource.CONNECTING;
  onopen: ((event: Event) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Set<Listener>>();

  constructor(url: string | URL) {
    this.url = String(url);
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: Listener) {
    const set = this.listeners.get(type) ?? new Set();
    set.add(listener);
    this.listeners.set(type, set);
  }

  removeEventListener(type: string, listener: Listener) {
    this.listeners.get(type)?.delete(listener);
  }

  close() {
    this.readyState = FakeEventSource.CLOSED;
  }

  get closed(): boolean {
    return this.readyState === FakeEventSource.CLOSED;
  }

  open() {
    act(() => {
      this.readyState = FakeEventSource.OPEN;
      this.onopen?.(new Event("open"));
    });
  }

  /** A named event whose data is `data`, as JSON unless it's a string already. */
  send(type: string, data: unknown = "") {
    if (this.closed) throw new Error(`send on a closed stream: ${this.url}`);
    const event = new MessageEvent(type, { data: typeof data === "string" ? data : JSON.stringify(data) });
    act(() => {
      for (const listener of this.listeners.get(type) ?? []) listener(event);
    });
  }

  drop() {
    act(() => {
      this.readyState = FakeEventSource.CONNECTING;
      this.onerror?.(new Event("error"));
    });
  }

  /** Async: what the app does next (a read, then a timer) runs on promises, which this settles. */
  async refuse() {
    act(() => {
      this.readyState = FakeEventSource.CLOSED;
      this.onerror?.(new Event("error"));
    });
    await settle();
  }
}

/** Puts the fake in place of the browser's EventSource, with no streams opened yet. */
export function fakeEventSource() {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
}

/** The newest stream opened. */
export function latest(): FakeEventSource {
  const source = FakeEventSource.instances.at(-1);
  if (source === undefined) throw new Error("no stream opened");
  return source;
}

/** Streams that aren't closed. */
export function openStreams(): FakeEventSource[] {
  return FakeEventSource.instances.filter((source) => !source.closed);
}
