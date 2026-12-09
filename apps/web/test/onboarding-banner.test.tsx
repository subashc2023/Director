import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Machine } from "../app/bindings/Machine";
import type { ProviderInfo } from "../app/bindings/ProviderInfo";
import { Conversation } from "../app/conversation";
import { modelMachines } from "../app/model-picker";
import type { ShellState } from "../app/shell-state";
import type { UsableTeam } from "../app/teams";
import { fakeEventSource } from "./support/event-source";
import { ok, stubFetch } from "./support/fetch";
import { InShell, shellState, stubLayout } from "./support/shell";

const OWN: UsableTeam = { id: 1, label: "Personal", name: "Personal", manages: true, personal: true };
const MEMBER: UsableTeam = { id: 5, label: "Family · Everyone", name: "Everyone", manages: false, personal: false };

/** OpenRouter as `/providers` lists it, with its API key `saved` or `missing`. */
function openRouter(source: "saved" | "missing"): ProviderInfo {
  const name = "OPENROUTER_API_KEY";
  return {
    id: "openrouter",
    label: "OpenRouter",
    base_url: "https://openrouter.test",
    inference_key: name,
    pricing: "estimated",
    keys: [{ name, label: "API key", used_for: "Model calls", source, last4: null, in_environment: false }],
  };
}

const KEY = openRouter("saved");
const NO_KEY = openRouter("missing");

function machine(offersModels: boolean): Machine {
  return {
    id: 4,
    name: "mac",
    os: "macos",
    online: true,
    offers_models: offersModels,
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
    last_seen_at: "2026-12-01T00:00:00.000Z",
    created_at: "2026-12-01T00:00:00.000Z",
  };
}

/** A draft for an account with these keys, machines and team, and what Settings it opened. */
function draft(setup: { providers: ProviderInfo[]; machines?: Machine[]; team?: UsableTeam }) {
  const own = setup.machines ?? [];
  const setSettings = vi.fn();
  const shell: ShellState = shellState({
    sessions: { status: "ready", data: [] },
    teams: { status: "ready", data: [setup.team ?? OWN] },
    providers: { status: "ready", data: setup.providers },
    machines: { status: "ready", data: { this_computer: false, machines: own, downloads: [] } },
    modelMachines: { status: "ready", data: modelMachines(own, []) },
    setSettings,
  });
  const view = render(
    <InShell value={shell}>
      <Conversation initial={null} inTeam={false} />
    </InShell>,
  );
  return { setSettings, unmount: view.unmount };
}

const banner = (name: string) => screen.queryByRole("region", { name });

beforeEach(() => {
  localStorage.clear();
  fakeEventSource();
  stubLayout();
  stubFetch(() => ok([]));
});

test("with nothing to run models on, it offers a key and a machine", () => {
  const { setSettings } = draft({ providers: [NO_KEY] });
  expect(banner("Add a model source")?.textContent).toContain("No models yet");
  expect(banner("Add a machine")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Add a key" }));
  expect(setSettings).toHaveBeenLastCalledWith("providers");
  fireEvent.click(screen.getByRole("button", { name: "Add a machine" }));
  expect(setSettings).toHaveBeenLastCalledWith("machines");
});

test("a member who can't add the team's keys is told to ask, and offered a machine", () => {
  draft({ providers: [NO_KEY], team: MEMBER });
  expect(banner("Add a model source")?.textContent).toContain("Ask an owner or admin");
  expect(screen.queryByRole("button", { name: "Add a key" })).toBeNull();
  expect(screen.getByRole("button", { name: "Add a machine" })).toBeDefined();
});

test("a machine serving models is enough, and nothing more is asked", () => {
  draft({ providers: [NO_KEY], machines: [machine(true)] });
  expect(banner("Add a model source")).toBeNull();
  expect(banner("Add a machine")).toBeNull();
});

test("with a key and no machine, it asks for one until Not now, which this device keeps", () => {
  const { unmount } = draft({ providers: [KEY] });
  expect(banner("Add a model source")).toBeNull();
  expect(banner("Add a machine")?.textContent).toContain("Bring your own machines");
  fireEvent.click(screen.getByRole("button", { name: "Not now" }));
  expect(banner("Add a machine")).toBeNull();
  unmount();
  draft({ providers: [KEY] });
  expect(banner("Add a machine")).toBeNull();
});

test("nothing shows while the catalogs load", () => {
  render(
    <InShell value={shellState({ sessions: { status: "ready", data: [] } })}>
      <Conversation initial={null} inTeam={false} />
    </InShell>,
  );
  expect(screen.queryByRole("region")).toBeNull();
});
