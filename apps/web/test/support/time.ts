import { act } from "@testing-library/react";
import { vi } from "vitest";

/**
 * Fakes `setTimeout` and `clearTimeout` only: the app's retries use them, and leaving the rest
 * real keeps `settle()` and React's own scheduling working.
 */
export function fakeTimers() {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
}

/** Lets every pending promise run (a read and what follows it), then renders. */
export async function settle() {
  await act(async () => {
    await new Promise((resolve) => setImmediate(resolve));
  });
}
