// Tests for Settings → Usage, Pool (app/pool-settings.tsx).
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import type { Pool } from "../app/bindings/Pool";
import { PoolSection } from "../app/pool-settings";
import type { UsableTeam } from "../app/teams";
import { ok, stubFetch } from "./support/fetch";

const OWN: UsableTeam = { id: 1, label: "Personal", name: "Personal", manages: true, personal: true };

const SPENT_HOUR: Pool = {
  added: 20_000_000_000,
  spent: 6_000_000_000,
  held: 0,
  left: 14_000_000_000,
  hourly: 5_000_000_000,
  this_hour: 5_000_000_000,
  go_on: false,
  refill_to: null,
};

test("a pool shows what is left and the hour; Go on and Add send what they say", async () => {
  const sent: { path: string; method: string; body: unknown }[] = [];
  stubFetch((path, init) => {
    if (init?.method) sent.push({ path, method: init.method, body: JSON.parse(String(init.body)) });
    return ok(SPENT_HOUR);
  });
  render(<PoolSection teams={[OWN]} />);

  expect(await screen.findByText("$14.00")).toBeTruthy();
  // Each call reloads the pool, so each step waits for it to show again.
  fireEvent.click(screen.getByRole("button", { name: "Go on" }));
  fireEvent.change(await screen.findByLabelText("Add"), { target: { value: "10" } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  fireEvent.change(await screen.findByLabelText("Weekly top-up to"), { target: { value: "25" } });
  const [, topUp] = screen.getAllByRole("button", { name: "Save" });
  if (topUp === undefined) throw new Error("the top-up's Save");
  fireEvent.click(topUp);
  await screen.findByLabelText("Add");
  expect(sent).toEqual([
    { path: "/teams/1/pool/go-on", method: "POST", body: {} },
    { path: "/teams/1/pool", method: "POST", body: { amount: 10_000_000_000 } },
    { path: "/teams/1/pool", method: "PATCH", body: { refill_to: 25_000_000_000 } },
  ]);
});
