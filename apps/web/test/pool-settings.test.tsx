// Tests for Settings → Usage, Pool (app/pool-settings.tsx).
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import type { KeyBalance } from "../app/bindings/KeyBalance";
import type { Pool } from "../app/bindings/Pool";
import { keyLine } from "../app/key-balances";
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
  keep_full_most: null,
  topped_this_month: 0,
};

const KEYS: KeyBalance[] = [
  {
    provider: "anthropic",
    balance: 50_000_000_000,
    spent: 9_000_000_000,
    left: 41_000_000_000,
    as_of: "2026-12-09T10:00:00.000Z",
    expires_on: "2027-01-31",
    read_from: "user",
    pace: { last_week: 3_000_000_000, unused: 20_000_000_000 },
  },
];

test("a pool shows what is left and the hour; Go on and Add send what they say", async () => {
  const sent: { path: string; method: string; body: unknown }[] = [];
  stubFetch((path, init) => {
    if (init?.method) sent.push({ path, method: init.method, body: JSON.parse(String(init.body)) });
    return ok(path.endsWith("/keys") ? KEYS : SPENT_HOUR);
  });
  render(<PoolSection teams={[OWN]} />);

  expect(await screen.findByText("$14.00")).toBeTruthy();
  // Each call reloads the pool, so each step waits for it to show again.
  fireEvent.click(screen.getByRole("button", { name: "Go on" }));
  fireEvent.change(await screen.findByLabelText("Add"), { target: { value: "10" } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  fireEvent.change(await screen.findByLabelText("Top up to"), { target: { value: "25" } });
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

test("a key's line says what it has, about so when counted here, its day and what its pace leaves", () => {
  const [key] = KEYS;
  if (key === undefined) throw new Error("a key");
  expect(keyLine(key)).toBe("Anthropic: about $41.00 left · expires Jan 31 · about $20.00 unused at this pace");
  expect(keyLine({ ...key, read_from: "provider", expires_on: null, pace: null })).toBe("Anthropic: $41.00 left");
});

test("a key's balance and day are entered, kept full is set, and a key is forgotten", async () => {
  const sent: { path: string; method: string; body: unknown }[] = [];
  stubFetch((path, init) => {
    if (init?.method) {
      sent.push({ path, method: init.method, body: init.body ? JSON.parse(String(init.body)) : null });
    }
    return ok(path.endsWith("/keys") ? KEYS : SPENT_HOUR);
  });
  render(<PoolSection teams={[OWN]} />);

  expect(await screen.findByText(/Anthropic: about \$41\.00 left/)).toBeTruthy();
  fireEvent.change(screen.getByLabelText("Key"), { target: { value: "openrouter" } });
  fireEvent.change(screen.getByLabelText("Has"), { target: { value: "18.20" } });
  fireEvent.change(screen.getByLabelText("Expires"), { target: { value: "2027-03-01" } });
  fireEvent.submit(screen.getByLabelText("Has").closest("form") as HTMLFormElement);
  fireEvent.click(await screen.findByRole("button", { name: "Forget" }));
  fireEvent.change(await screen.findByLabelText("Most a month"), { target: { value: "60" } });
  fireEvent.submit(screen.getByLabelText("Most a month").closest("form") as HTMLFormElement);
  await screen.findByLabelText("Has");
  expect(sent).toEqual([
    {
      path: "/teams/1/pool/keys/openrouter",
      method: "PUT",
      body: { balance: 18_200_000_000, expires_on: "2027-03-01" },
    },
    { path: "/teams/1/pool/keys/anthropic", method: "DELETE", body: null },
    { path: "/teams/1/pool", method: "PATCH", body: { keep_full_most: 60_000_000_000 } },
  ]);
});
