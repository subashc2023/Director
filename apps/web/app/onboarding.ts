/** A banner over the empty draft: what's missing to start a chat, then what's worth adding. */
export type OnboardingBanner = "supply" | "machine";

/**
 * Which banner shows over an empty draft, if any. "supply" while nothing can run a model for the
 * draft's team: no ready key and no machine serving models (yours, or one shared with the team).
 * Once something can, "machine" while the account has no machine and hasn't said Not now on this
 * device. One at a time: the first offers a machine too.
 */
export function onboardingBanner(input: {
  keyReady: boolean;
  machineModels: boolean;
  machines: number;
  machineHidden: boolean;
}): OnboardingBanner | null {
  if (!input.keyReady && !input.machineModels) return "supply";
  if (input.machines === 0 && !input.machineHidden) return "machine";
  return null;
}
