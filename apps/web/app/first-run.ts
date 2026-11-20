/** A step of setting up that the first run's checklist offers. */
export type FirstRunStep = "key" | "machine";

/**
 * What's left to set up, shown under the empty draft only while the account has no chats: a key
 * until a provider is ready, and a machine (optional) until there is one. Picking a model is no
 * step: the default is chosen once a key works.
 */
export function firstRunSteps(input: { chats: number; providerReady: boolean; machines: number }): FirstRunStep[] {
  if (input.chats > 0) return [];
  const steps: FirstRunStep[] = [];
  if (!input.providerReady) steps.push("key");
  if (input.machines === 0) steps.push("machine");
  return steps;
}
