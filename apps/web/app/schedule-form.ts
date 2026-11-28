import type { UsdNanos } from "./bindings/UsdNanos";
import { runsPerMonth } from "./schedule-time.ts";

/** The longest message a schedule saves (`ScheduleSpec::text`). */
export const MAX_TEXT = 19_500;
/** The longest name a schedule has. */
export const MAX_NAME = 80;

const NANOS_PER_USD = 1e9;

/** The nanodollars of a dollar amount as typed ("1.50", "$2"), or null when it isn't more than zero. */
export function parseDollars(text: string): UsdNanos | null {
  const match = /^\$?\s*(\d+(?:\.\d{0,9})?|\.\d{1,9})$/.exec(text.trim());
  if (match === null) return null;
  const nanos = Math.round(Number(match[1]) * NANOS_PER_USD);
  return nanos > 0 && Number.isSafeInteger(nanos) ? nanos : null;
}

/** A budget in nanodollars as the dollars field shows it: "1.5", "0.25". */
export function dollarsText(nanos: UsdNanos): string {
  return String(nanos / NANOS_PER_USD);
}

/** What a schedule may spend in a month at most: its budget times its runs a month. */
export function monthlyMost(budget: UsdNanos, days: number): UsdNanos {
  return Math.round(budget * runsPerMonth(days));
}
