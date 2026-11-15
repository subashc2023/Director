// Tests for what the model dropdown lists and what choosing from it sets (app/model-picker.ts).
import assert from "node:assert/strict";
import {
  levelChoices,
  levelLabel,
  modelSource,
  moreRows,
  pickConfig,
  pickOnMachine,
  pinnedList,
  sourceMachine,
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

  "pinning adds at the end and unpinning takes out only that pin"() {
    const pins = [pin("openai", "a"), pin("openai", "b")];
    assert.deepEqual(togglePin(pins, pin("ollama", "c")), [...pins, pin("ollama", "c")]);
    assert.deepEqual(togglePin(pins, pin("openai", "a")), [pin("openai", "b")]);
  },

  "more models lists what the rules show and what is pinned, sorted by name"() {
    const listed = [model("zeta", [], null), model("alpha", [], null), model("hidden", [], null), model("kept", [], null)];
    const rows = moreRows("openai", listed, new Set(["zeta", "alpha"]), [pin("openai", "kept")], "");
    assert.deepEqual(ids(rows), ["alpha", "kept", "zeta"]);
    assert.ok(rows.every((row) => row.model !== null));
  },

  "a pinned id the provider no longer lists stays, so it can be unpinned"() {
    const rows = moreRows("openai", [model("a", [], null)], new Set(["a"]), [pin("openai", "gone"), pin("anthropic", "x")], "");
    assert.deepEqual(
      rows.map((row) => [row.id, row.model === null]),
      [
        ["a", false],
        ["gone", true],
      ],
    );
  },

  "search matches names and ids, in any case"() {
    const listed = [model("gpt-6.1", [], null, { name: "GPT 6.1" }), model("o9", [], null, { name: "Orion" })];
    const shown = new Set(["gpt-6.1", "o9"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "  orI ")), ["o9"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "GPT-6")), ["gpt-6.1"]);
    assert.deepEqual(ids(moreRows("openai", listed, shown, [], "nothing")), []);
  },
};

let failed = 0;
for (const [name, run] of Object.entries(tests)) {
  try {
    run();
  } catch (err) {
    failed += 1;
    console.error(`model picker: FAILED: ${name}\n${err.message}`);
  }
}
if (failed > 0) process.exit(1);
console.log(`model picker: OK (${Object.keys(tests).length} checks)`);
