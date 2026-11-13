// Tests for how the account's model-visibility rules apply (app/model-visibility.ts), which
// decides what the model picker lists and what the settings' Models tree shows as checked.
import assert from "node:assert/strict";
import { isShown, pickable, setScope, tri } from "../app/model-visibility.ts";

const rule = (provider, group, family, model, shown) => ({ provider, group, family, model, shown });
const place = (provider, group, family, model) => ({ provider, group, family, model });

const tests = {
  "with no rule a model is shown"() {
    assert.equal(isShown([], place("openai", null, "GPT 6", "gpt-6")), true);
  },

  "a provider rule covers all its models and no other provider's"() {
    const rules = [rule("openai", null, null, null, false)];
    assert.equal(isShown(rules, place("openai", null, "GPT 6", "gpt-6")), false);
    assert.equal(isShown(rules, place("anthropic", null, "Claude 5.5", "claude-haiku-5-5")), true);
  },

  "the most specific rule wins, whatever the order"() {
    const provider = rule("openrouter", null, null, null, false);
    const group = rule("openrouter", "openai", null, null, true);
    const family = rule("openrouter", "openai", "GPT 6", null, false);
    const model = rule("openrouter", "openai", "GPT 6", "openai/gpt-6-luna", true);
    const luna = place("openrouter", "openai", "GPT 6", "openai/gpt-6-luna");
    const terra = place("openrouter", "openai", "GPT 6", "openai/gpt-6-terra");
    const five = place("openrouter", "openai", "GPT 5", "openai/gpt-5");
    const other = place("openrouter", "google", "Gemini 3.5", "google/gemini-3.5-pro");
    for (const rules of [
      [provider, group, family, model],
      [model, family, group, provider],
      [family, provider, model, group],
    ]) {
      assert.equal(isShown(rules, luna), true);
      assert.equal(isShown(rules, terra), false);
      assert.equal(isShown(rules, five), true);
      assert.equal(isShown(rules, other), false);
    }
  },

  "a family rule covers a model that appears later"() {
    const only55 = [rule("anthropic", null, null, null, false), rule("anthropic", null, "Claude 5.5", null, true)];
    assert.equal(isShown(only55, place("anthropic", null, "Claude 5.5", "claude-opus-5-5")), true);
    assert.equal(isShown(only55, place("anthropic", null, "Claude 4.5", "claude-opus-4-5")), false);
  },

  "a family rule names a group only when the rule does"() {
    const rules = [rule("openrouter", null, "GPT 6", null, false)];
    assert.equal(isShown(rules, place("openrouter", "openai", "GPT 6", "openai/gpt-6")), false);
    assert.equal(isShown(rules, place("openrouter", "azure", "GPT 6", "azure/gpt-6")), false);
    const inGroup = [rule("openrouter", "openai", "GPT 6", null, false)];
    assert.equal(isShown(inGroup, place("openrouter", "azure", "GPT 6", "azure/gpt-6")), true);
  },

  "toggling a node writes one rule for it and removes the rules beneath it"() {
    const kept = rule("openai", null, "GPT 5", null, false);
    const other = rule("anthropic", null, null, null, false);
    const rules = [
      kept,
      other,
      rule("openai", null, "GPT 6", null, false),
      rule("openai", null, "GPT 6", "gpt-6-luna", true),
      rule("openai", null, "GPT 6.1", "gpt-6.1-terra", true),
    ];
    // A family: its own rule and its models', not a sibling family's.
    assert.deepEqual(setScope(rules, { provider: "openai", group: null, family: "GPT 6", model: null }, true), [
      kept,
      other,
      rule("openai", null, "GPT 6.1", "gpt-6.1-terra", true),
      rule("openai", null, "GPT 6", null, true),
    ]);
    // A provider: everything of that provider, nothing of another.
    assert.deepEqual(
      setScope(rules, { provider: "openai", group: null, family: null, model: null }, false),
      [other, rule("openai", null, null, null, false)],
    );
    // A model replaces its own rule.
    const model = { provider: "openai", group: null, family: "GPT 6", model: "gpt-6-luna" };
    assert.deepEqual(setScope(rules, model, false).filter((r) => r.model === "gpt-6-luna"), [
      rule("openai", null, "GPT 6", "gpt-6-luna", false),
    ]);
    // The input is not changed.
    assert.equal(rules.length, 5);
  },

  "a toggled node then reads back as set, with its models following it"() {
    const family = { provider: "openrouter", group: "openai", family: "GPT 6", model: null };
    const luna = place("openrouter", "openai", "GPT 6", "openai/gpt-6-luna");
    let rules = setScope([], { provider: "openrouter", group: null, family: null, model: null }, false);
    assert.equal(isShown(rules, luna), false);
    rules = setScope(rules, family, true);
    assert.equal(isShown(rules, luna), true);
    rules = setScope(rules, { ...family, model: luna.model }, false);
    assert.equal(isShown(rules, luna), false);
    assert.equal(isShown(rules, place("openrouter", "openai", "GPT 6", "openai/gpt-6-terra")), true);
  },

  "the picker lists the shown models and the session's own model even when hidden"() {
    const models = [
      { id: "gpt-6", group: null, family: "GPT 6" },
      { id: "gpt-5", group: null, family: "GPT 5" },
    ];
    const rules = [rule("openai", null, "GPT 5", null, false)];
    assert.deepEqual(
      pickable(models, "openai", rules, null).map((m) => m.id),
      ["gpt-6"],
    );
    assert.deepEqual(
      pickable(models, "openai", rules, "gpt-5").map((m) => m.id),
      ["gpt-6", "gpt-5"],
    );
    // A current model the provider doesn't list is not invented here.
    assert.deepEqual(
      pickable(models, "openai", rules, "gone").map((m) => m.id),
      ["gpt-6"],
    );
  },

  "a node is all, none or some by how many of its models are shown"() {
    assert.deepEqual([tri(3, 3), tri(0, 3), tri(1, 3)], ["all", "none", "some"]);
  },
};

let failed = 0;
for (const [name, run] of Object.entries(tests)) {
  try {
    run();
  } catch (err) {
    failed += 1;
    console.error(`model visibility: FAILED: ${name}\n${err.message}`);
  }
}
if (failed > 0) process.exit(1);
console.log(`model visibility: OK (${Object.keys(tests).length} checks)`);
