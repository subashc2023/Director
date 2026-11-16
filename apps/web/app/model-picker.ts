// What the model dropdown (model-menu.tsx) lists and what choosing from it sets. Type imports
// only, so scripts/check-model-picker.mjs can run it.
import type { Effort } from "./bindings/Effort";
import type { Machine } from "./bindings/Machine";
import type { ModelPin } from "./bindings/ModelPin";
import type { ProviderModel } from "./bindings/ProviderModel";
import type { TeamMachine } from "./bindings/TeamMachine";

/** The provider whose models run on one of the account's machines (`model_machine_id`). */
export const MACHINE_PROVIDER = "machine";

/** What choosing a model sets on the chat (`ConfigPatch`'s fields of the same names). */
export interface Pick {
  provider: string;
  model: string;
  /** null: the model's default level. */
  effort: Effort | null;
  /** null: the daemon's default (8,192), for a model whose provider doesn't say its limit. */
  maxOutputTokens: number | null;
  /** The machine the model runs on, for `MACHINE_PROVIDER`; null for every other provider. */
  modelMachineId: number | null;
}

/**
 * What choosing `provider`'s `model` sends, given the chat's current thinking level: the level
 * carries over when the model takes it, else the model's default; a reply may use the model's
 * whole output limit.
 */
export function pickConfig(provider: string, model: ProviderModel, effort: Effort | null): Pick {
  return {
    provider,
    model: model.id,
    effort: effort !== null && model.efforts.includes(effort) ? effort : null,
    maxOutputTokens: model.max_output_tokens,
    modelMachineId: null,
  };
}

/** What choosing `model` from machine `machineId`'s model server sends (`pickConfig`'s rules). */
export function pickOnMachine(machineId: number, model: ProviderModel, effort: Effort | null): Pick {
  return { ...pickConfig(MACHINE_PROVIDER, model, effort), modelMachineId: machineId };
}

/**
 * Which model list a chat's model is in: its provider's, or for `MACHINE_PROVIDER` its machine's
 * (`machine:<id>`; null once that machine was removed).
 */
export function modelSource(provider: string, machineId: number | null): string | null {
  if (provider !== MACHINE_PROVIDER) return provider;
  return machineId === null ? null : `machine:${machineId}`;
}

/** The machine a `modelSource` names, if it names one. */
export function sourceMachine(source: string): number | null {
  return source.startsWith("machine:") ? Number(source.slice("machine:".length)) : null;
}

/** A machine whose models a chat may run on: one of the account's, or one shared with the chat's team. */
export interface ModelMachine {
  id: number;
  name: string;
  /** Whose it is, for one shared with the team; null for one of the account's own. */
  owner: string | null;
  online: boolean;
  offers_models: boolean;
}

/**
 * The machines a chat in a team may run its model on: the account's own (`GET /machines`), in
 * their order, then those shared with the team (`GET /teams/:id/machines`) that aren't the
 * account's (`mine`), in theirs. An own machine shared with the team shows once, as the account's.
 */
export function modelMachines(own: readonly Machine[], shared: readonly TeamMachine[]): ModelMachine[] {
  const mine = own.map(({ id, name, online, offers_models }) => ({ id, name, owner: null, online, offers_models }));
  const theirs = shared
    .filter((machine) => !machine.mine)
    .map(({ id, name, owner, online, offers_models }) => ({ id, name, owner, online, offers_models }));
  return [...mine, ...theirs];
}

/** A machine as the model menu heads its models: its name, and for a shared one whose it is. */
export function machineLabel(machine: ModelMachine): string {
  return machine.owner === null ? machine.name : `${machine.name} · ${machine.owner}`;
}

export const EFFORT_LABELS: Record<Effort, string> = {
  none: "Off",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
};

/**
 * The thinking level a chat runs at, as the dropdown names it: the level picked, else the
 * model's default when its provider says which, else "Default". null when the model has no
 * levels to pick and none is picked (or the model isn't known).
 */
export function levelLabel(model: ProviderModel | undefined, effort: Effort | null): string | null {
  if (effort !== null) return EFFORT_LABELS[effort];
  if (model === undefined || model.efforts.length === 0) return null;
  return model.default_effort === null ? "Default" : EFFORT_LABELS[model.default_effort];
}

/**
 * The levels the Thinking side menu offers after Default, strongest first: the model's, and a
 * picked level it doesn't list (set before a model change or through the API) first, so the
 * menu never shows another level as picked.
 */
export function levelChoices(model: ProviderModel, effort: Effort | null): Effort[] {
  return effort !== null && !model.efforts.includes(effort) ? [effort, ...model.efforts] : model.efforts;
}

export const samePin = (a: ModelPin, b: ModelPin): boolean => a.provider === b.provider && a.model === b.model;

/** The pinned list: the pins in the order pinned, after the chat's model when it isn't pinned. */
export function pinnedList(pins: readonly ModelPin[], current: ModelPin | null): ModelPin[] {
  return current === null || pins.some((pin) => samePin(pin, current)) ? [...pins] : [current, ...pins];
}

/** `pins` with `pin` added at the end, or taken out when it is there. */
export function togglePin(pins: readonly ModelPin[], pin: ModelPin): ModelPin[] {
  return pins.some((p) => samePin(p, pin)) ? pins.filter((p) => !samePin(p, pin)) : [...pins, pin];
}

/** A More models row: one of the provider's models, or (`model` null) a pinned id it doesn't list. */
export interface MoreRow {
  id: string;
  name: string;
  model: ProviderModel | null;
}

/**
 * One provider's rows in More models: its `listed` models whose ids are in `shown` (what the
 * visibility rules show, `pickable`) or pinned, then pinned ids the list lacks, so they can still
 * be unpinned. Sorted by name; only those whose name or id contains `query`, in any case.
 */
export function moreRows(
  provider: string,
  listed: readonly ProviderModel[],
  shown: ReadonlySet<string>,
  pins: readonly ModelPin[],
  query: string,
): MoreRow[] {
  const pinned = new Set(pins.filter((pin) => pin.provider === provider).map((pin) => pin.model));
  const rows: MoreRow[] = listed
    .filter((model) => shown.has(model.id) || pinned.has(model.id))
    .map((model) => ({ id: model.id, name: model.name, model }));
  for (const id of pinned) {
    if (!listed.some((model) => model.id === id)) rows.push({ id, name: id, model: null });
  }
  const needle = query.trim().toLowerCase();
  return rows
    .filter((row) => needle === "" || row.name.toLowerCase().includes(needle) || row.id.toLowerCase().includes(needle))
    .sort((a, b) => a.name.localeCompare(b.name));
}
