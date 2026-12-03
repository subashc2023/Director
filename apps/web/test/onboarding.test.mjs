// Tests for the banner over an empty draft (app/onboarding.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { onboardingBanner } from "../app/onboarding.ts";

const NEW = { keyReady: false, machineModels: false, machines: 0, machineHidden: false };

test("a new account is asked for something to run models on first", () => {
  assert.equal(onboardingBanner(NEW), "supply");
});

test("a key or a machine serving models is enough to start", () => {
  assert.equal(onboardingBanner({ ...NEW, keyReady: true, machines: 1 }), null);
  assert.equal(onboardingBanner({ ...NEW, machineModels: true, machines: 1 }), null);
});

test("a machine with no models doesn't count as something to run on", () => {
  assert.equal(onboardingBanner({ ...NEW, machines: 1 }), "supply");
});

test("without a machine, it asks for one once a key works, until Not now", () => {
  assert.equal(onboardingBanner({ ...NEW, keyReady: true }), "machine");
  assert.equal(onboardingBanner({ ...NEW, keyReady: true, machineHidden: true }), null);
});

test("a machine shared with the team serves models, but isn't the account's own", () => {
  assert.equal(onboardingBanner({ ...NEW, machineModels: true }), "machine");
});

test("Not now never hides the missing supply", () => {
  assert.equal(onboardingBanner({ ...NEW, machineHidden: true }), "supply");
});
