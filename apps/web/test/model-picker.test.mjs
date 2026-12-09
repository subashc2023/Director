// Tests for what the model dropdown lists and what choosing from it sets (app/model-picker.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import {
  agentMachineName,
  chipName,
  lastChatModel,
  levelChoices,
  levelLabel,
  machineLabel,
  modelAlias,
  modelMachines,
  modelSource,
  moreRows,
  pickConfig,
  pickOnMachine,
  pinnedList,
  sourceMachine,
  tierChoices,
  togglePin,
} from "../app/model-picker.ts";

const model = (id, efforts, max_output_tokens, extra = {}) => ({
  id,
  name: id,
  efforts,
  max_output_tokens,
  default_effort: null,
  ...extra,
});
const pin = (provider, model) => ({ provider, model });
const ids = (rows) => rows.map((row) => row.id);

const tests = {
  "the chip drops OpenRouter's vendor, and only OpenRouter's"() {
    assert.equal(chipName("openrouter", "Anthropic: Claude Haiku 5.5"), "Claude Haiku 5.5");
    assert.equal(chipName("openrouter", "Qwen: Qwen3 Coder: Exacto"), "Qwen3 Coder: Exacto");
    assert.equal(chipName("openrouter", "Auto Router"), "Auto Router");
    assert.equal(chipName("anthropic", "Claude Haiku 5.5"), "Claude Haiku 5.5");
    assert.equal(chipName("machine", "Org: a local model"), "Org: a local model");
    assert.equal(chipName(null, "vendor/model"), "vendor/model");
  },
  "a reply may use the model's whole output limit"() {
    assert.equal(pickConfig("anthropic", model("claude-opus-5-5", [], 128_000), null).maxOutputTokens, 128_000);
  },

  "a model whose provider doesn't say its limit gets the daemon's default"() {
    assert.equal(pickConfig("ollama", model("llama3.2:3b", [], null), null).maxOutputTokens, null);
  },

  "the thinking level carries over when the new model takes it"() {
    assert.equal(pickConfig("openai", model("gpt-6.1", ["high", "medium", "low"], 128_000), "medium").effort, "medium");
  },

  "a level the new model doesn't take falls back to its default"() {
    assert.equal(pickConfig("openai", model("gpt-6.1", ["high", "low"], 128_000), "max").effort, null);
    assert.equal(pickConfig("ollama", model("llama3.2:3b", [], null), "high").effort, null);
  },

  "no level stays no level"() {
    assert.equal(pickConfig("openai", model("gpt-6.1", ["high"], 128_000), null).effort, null);
  },

  "the pick names the model and its provider"() {
    const pick = pickConfig("openrouter", model("openai/gpt-6.1", [], null), null);
    assert.deepEqual([pick.provider, pick.model], ["openrouter", "openai/gpt-6.1"]);
  },

  "a provider's model runs on no machine, so picking one leaves the chat's machine model"() {
    assert.equal(pickConfig("anthropic", model("claude-opus-5-5", [], 128_000), null).modelMachineId, null);
  },

  "a machine's model names the machine, under the machine provider"() {
    const pick = pickOnMachine(3, model("qwen3:8b", [], null), "high");
    assert.deepEqual([pick.provider, pick.model, pick.modelMachineId, pick.effort], ["machine", "qwen3:8b", 3, null]);
  },

  "a chat's model is listed by its provider, or by its machine"() {
    assert.equal(modelSource("openrouter", null), "openrouter");
    assert.equal(modelSource("machine", 3), "machine:3");
    assert.equal(modelSource("machine", null), null);
    assert.equal(sourceMachine("machine:3"), 3);
    assert.equal(sourceMachine("ollama"), null);
  },

  "the account's machines come first, then the team's shared ones, each once"() {
    const own = (id, name) => ({
      id,
      name,
      os: "linux",
      online: true,
      offers_models: true,
      shares: [],
      model_teams: [],
    });
    const shared = (id, name, owner, mine) => ({ id, name, owner, mine, online: true, offers_models: true });
    const listed = modelMachines(
      [own(1, "gufo"), own(2, "attic")],
      [shared(7, "box", "Bob", false), shared(1, "gufo", "Ana", true), shared(5, "rack", "Cy", false)],
    );
    assert.deepEqual(
      listed.map((m) => [m.id, machineLabel(m)]),
      [
        [1, "gufo"],
        [2, "attic"],
        [7, "box · Bob"],
        [5, "rack · Cy"],
      ],
    );
    assert.ok(!Object.hasOwn(listed[0], "shares"), "a machine's folders stay out of the model menu");
  },

  "the account's own machine, shared with the team, isn't shown as someone else's"() {
    const listed = modelMachines(
      [],
      [{ id: 1, name: "gufo", owner: "Ana", mine: true, online: true, offers_models: true }],
    );
    assert.deepEqual(listed, []);
  },

  "the level shown is the one picked, else the model's default, else Default"() {
    assert.equal(levelLabel(model("m", ["high", "low"], null), "low"), "Low");
    assert.equal(levelLabel(model("m", ["high", "low"], null, { default_effort: "high" }), null), "High");
    assert.equal(levelLabel(model("m", ["high", "low"], null), null), "Default");
  },

  "a model with no levels shows none, unless one is picked"() {
    assert.equal(levelLabel(model("m", [], null), null), null);
    assert.equal(levelLabel(undefined, null), null);
    assert.equal(levelLabel(model("m", [], null), "high"), "High");
  },

  "a picked level the model doesn't list is offered first, so it shows as picked"() {
    assert.deepEqual(levelChoices(model("m", ["high", "low"], null), "max"), ["max", "high", "low"]);
    assert.deepEqual(levelChoices(model("m", ["high", "low"], null), "low"), ["high", "low"]);
  },

  "the pinned list keeps the pinned order and adds the chat's model first when it isn't pinned"() {
    const pins = [pin("openai", "b"), pin("anthropic", "a")];
    assert.deepEqual(pinnedList(pins, pin("ollama", "c")), [pin("ollama", "c"), ...pins]);
    assert.deepEqual(pinnedList(pins, pin("anthropic", "a")), pins);
    assert.deepEqual(pinnedList(pins, null), pins);
    assert.deepEqual(pinnedList([], pin("ollama", "c")), [pin("ollama", "c")]);
  },

  "the same model id from another provider is another pin"() {
    assert.equal(pinnedList([pin("openrouter", "x")], pin("anthropic", "x")).length, 2);
    assert.equal(togglePin([pin("openrouter", "x")], pin("anthropic", "x")).length, 2);
  },

  "a tier can be a pinned model or a machine's, named as agents name the machine"() {
    const own = { id: 1, name: "TOWER", owner: null, online: true, offers_models: true };
    const shared = { id: 2, name: "gufo", owner: "Ana", online: true, offers_models: true };
    const label = (provider) => ({ openai: "OpenAI" })[provider] ?? provider;
    const pins = [pin("openai", "gpt-6.1"), pin("machine", "qwen3:8b")];
    const machines = [
      { machine: own, models: ["qwen3:8b"] },
      { machine: shared, models: ["llama4"] },
    ];
    const choices = tierChoices(pins, machines, null, label);
    assert.deepEqual(
      choices.map(({ label, group, choice }) => [label, group, choice.on]),
      [
        ["gpt-6.1 · OpenAI", null, null],
        ["qwen3:8b", "TOWER", "TOWER"],
        ["llama4", "gufo · Ana", "gufo (Ana)"],
      ],
    );
    assert.equal(agentMachineName(shared), "gufo (Ana)");
    // The tier's model stays shown while it isn't listed, and isn't listed twice when it is.
    const gone = { provider: "machine", model: "qwen3:8b", on: "attic" };
    assert.deepEqual(tierChoices(pins, machines, gone, label).at(-1), {
      label: "qwen3:8b · attic (not listed now)",
      group: null,
      choice: gone,
    });
    const listed = { provider: "openai", model: "gpt-6.1", on: null };
    assert.equal(tierChoices(pins, machines, listed, label).length, 3);
  },

  "pinning adds at the end and unpinning takes out only that pin"() {
    const pins = [pin("openai", "a"), pin("openai", "b")];
    assert.deepEqual(togglePin(pins, pin("ollama", "c")), [...pins, pin("ollama", "c")]);
    assert.deepEqual(togglePin(pins, pin("openai", "a")), [pin("openai", "b")]);
  },

  "more models lists what the rules show and what is pinned, sorted by name"() {
    const listed = [
      model("zeta", [], null),
      model("alpha", [], null),
      model("hidden", [], null),
      model("kept", [], null),
    ];
    const rows = moreRows("openai", listed, new Set(["zeta", "alpha"]), [pin("openai", "kept")], "");
    assert.deepEqual(ids(rows), ["alpha", "kept", "zeta"]);
    assert.ok(rows.every((row) => row.model !== null));
  },

  "a pinned id the provider no longer lists stays, so it can be unpinned"() {
    const rows = moreRows(
      "openai",
      [model("a", [], null)],
      new Set(["a"]),
      [pin("openai", "gone"), pin("anthropic", "x")],
      "",
    );
    assert.deepEqual(
      rows.map((row) => [row.id, row.model === null]),
      [
        ["a", false],
        ["gone", true],
      ],
    );
  },

  "a Claude model's alias is its tier and version, from any provider's id"() {
    assert.equal(modelAlias("claude-opus-5-5"), "Opus 5.5");
    assert.equal(modelAlias("claude-haiku-4-5-20251001"), "Haiku 4.5");
    assert.equal(modelAlias("anthropic/claude-fable-5.2"), "Fable 5.2");
    assert.equal(modelAlias("claude-sonnet-4"), "Sonnet 4");
    assert.equal(modelAlias("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
    assert.equal(modelAlias("opus"), "Opus");
  },

  "any other alias is its id without the author and the date"() {
    assert.equal(modelAlias("gpt-6.1-terra"), "gpt-6.1-terra");
    assert.equal(modelAlias("gpt-5.4-nano-2026-03-17"), "gpt-5.4-nano");
    assert.equal(modelAlias("openai/gpt-4o-2024-05-13"), "gpt-4o");
    assert.equal(modelAlias("qwen3:8b"), "qwen3:8b");
    assert.equal(modelAlias("claude-x-20261007"), "claude-x");
    assert.equal(modelAlias("claude-opus-5-5-thinking"), "claude-opus-5-5-thinking");
  },

  "search matches names and ids, in any case"() {
    const listed = [model("gpt-6.1", [], null, { name: "GPT 6.1" }), model("o9", [], null, { name: "Orion" })];
    const shown = new Set(["gpt-6.1", "o9"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "  orI ")), ["o9"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "GPT-6")), ["gpt-6.1"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "nothing")), []);
  },

  "a new chat starts on the chat used last, by when, not by the list's starred-first order"() {
    const chat = (id, model, updated_at, more = {}) => ({
      id,
      provider: "anthropic",
      model,
      effort: null,
      max_output_tokens: null,
      model_machine_id: null,
      parent_id: null,
      schedule_id: null,
      ticket_id: null,
      shared: false,
      shared_by: null,
      updated_at,
      ...more,
    });
    const starred = chat(1, "claude-haiku-5-5", "2026-11-20T09:00:00Z", { starred: true });
    const used = chat(2, "claude-opus-5-5", "2026-11-30T09:00:00Z", { effort: "high" });
    const runs = () => true;
    assert.deepEqual(lastChatModel([starred, used], runs), {
      provider: "anthropic",
      model: "claude-opus-5-5",
      effort: "high",
      maxOutputTokens: null,
      modelMachineId: null,
    });
    assert.equal(
      lastChatModel([starred, used], (provider) => provider !== "anthropic"),
      null,
    );
    assert.equal(lastChatModel([], runs), null);
  },
};

for (const [name, run] of Object.entries(tests)) test(name, run);
