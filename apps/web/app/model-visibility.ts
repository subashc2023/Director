// Which models the picker shows: the account's rules (crates/directord/src/visibility.rs) applied
// to a provider's models. Type imports only, so scripts/check-model-visibility.mjs can run it.
import type { VisibilityRule } from "./bindings/VisibilityRule";

/** Where a model sits in a provider's tree: what a rule's fields are matched against. */
export interface ModelPlace {
  provider: string;
  group: string | null;
  family: string;
  model: string;
}

/** A tree node: a rule scope. A deeper field is only set along with the ones above it. */
export type Scope = Pick<VisibilityRule, "provider" | "group" | "family" | "model">;

const matches = (rule: Scope, place: ModelPlace): boolean =>
  rule.provider === place.provider &&
  (rule.group === null || rule.group === place.group) &&
  (rule.family === null || rule.family === place.family) &&
  (rule.model === null || rule.model === place.model);

/** Model beats family beats group beats provider. */
const specificity = (rule: Scope): number =>
  (rule.model === null ? 0 : 4) + (rule.family === null ? 0 : 2) + (rule.group === null ? 0 : 1);

/**
 * Whether the model is shown: what the most specific matching rule says, and shown when none
 * matches. The daemon refuses two rules with one scope, so there is no tie to break.
 */
export function isShown(rules: readonly VisibilityRule[], place: ModelPlace): boolean {
  let best: VisibilityRule | null = null;
  for (const rule of rules) {
    if (matches(rule, place) && (best === null || specificity(rule) > specificity(best))) best = rule;
  }
  return best?.shown ?? true;
}

/** Whether `rule` is `scope` itself or something beneath it. */
const within = (rule: VisibilityRule, scope: Scope): boolean =>
  rule.provider === scope.provider &&
  (scope.group === null || rule.group === scope.group) &&
  (scope.family === null || rule.family === scope.family) &&
  (scope.model === null || rule.model === scope.model);

/** `rules` with `scope` set to `shown`: one rule for it, and none left beneath it. */
export function setScope(rules: readonly VisibilityRule[], scope: Scope, shown: boolean): VisibilityRule[] {
  return [...rules.filter((rule) => !within(rule, scope)), { ...scope, shown }];
}

/**
 * The models to list: the shown ones, and `current` (a session's model) even when it is hidden,
 * so a select never has to show another model.
 */
export function pickable<T extends { id: string; group: string | null; family: string }>(
  models: readonly T[],
  provider: string,
  rules: readonly VisibilityRule[],
  current: string | null,
): T[] {
  return models.filter(
    (m) => m.id === current || isShown(rules, { provider, group: m.group, family: m.family, model: m.id }),
  );
}

/** "all": every model below is shown; "none": none is; "some": a mix. */
export type Tri = "all" | "none" | "some";

export function tri(shown: number, total: number): Tri {
  if (shown === total) return "all";
  return shown === 0 ? "none" : "some";
}
