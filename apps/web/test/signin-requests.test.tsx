import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test } from "vitest";
import type { SignInRequest } from "../app/bindings/SignInRequest";
import { SignInRequests } from "../app/signin-requests";
import { FakeEventSource, fakeEventSource, latest } from "./support/event-source";
import { ok, stubFetch } from "./support/fetch";
import { settle } from "./support/time";

const request = (id: string, device: string, numbers: [number, number, number]) =>
  ({ id, device, address: null, numbers, waited_secs: 3 }) as SignInRequest;

beforeEach(fakeEventSource);

test("a limited login opens no stream", () => {
  render(<SignInRequests limited />);
  expect(FakeEventSource.instances).toHaveLength(0);
});

test("a renew opens a new stream in place of the old one", () => {
  render(<SignInRequests limited={false} />);
  const first = latest();
  expect(first.url).toBe("/api/me/events");
  first.send("renew");
  expect(first.closed).toBe(true);
  expect(FakeEventSource.instances).toHaveLength(2);
  expect(latest().closed).toBe(false);
});

test("the oldest request shows, and the next one after it's denied", async () => {
  const { paths } = stubFetch(() => ok(null));
  render(<SignInRequests limited={false} />);
  expect(screen.queryByRole("alertdialog")).toBeNull();
  latest().send("signin_requests", [request("a", "Pixel", [12, 34, 56]), request("b", "iPad", [1, 2, 3])]);
  expect(screen.getByRole("heading").textContent).toBe("Sign in on Pixel?");
  expect(screen.getByRole("button", { name: "34" })).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "Deny" }));
  await settle();
  expect(paths()).toEqual(["/me/signin-requests/a/deny"]);
  expect(screen.getByRole("heading").textContent).toBe("Sign in on iPad?");
});

test("unmounting closes the stream", () => {
  const { unmount } = render(<SignInRequests limited={false} />);
  unmount();
  expect(latest().closed).toBe(true);
});
