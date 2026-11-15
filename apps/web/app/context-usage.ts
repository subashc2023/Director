import type { SessionContext } from "./bindings/SessionContext";
import { compactTokens } from "./format";

export interface ContextUsage {
  /** System prompt, tool definitions and messages: what the next call will send. */
  used: number;
  /** The model's context window, as its provider lists it or as the daemon assumes it. */
  length: number;
  /** Whether `length` is assumed: the provider doesn't list the model's window. */
  assumed: boolean;
  /** `used` as a share of `length`, 0 to 100 and over; null for a window of 0. */
  percent: number | null;
  /** What the window has left; never below 0. */
  free: number;
}

export function contextUsage(context: SessionContext): ContextUsage {
  const used = context.system_prompt_tokens + context.tool_tokens + context.message_tokens;
  const length = context.window_tokens;
  return {
    used,
    length,
    assumed: !context.window_known,
    percent: length === 0 ? null : (used / length) * 100,
    free: Math.max(0, length - used),
  };
}

/** "≈9%", or the token count for a window of 0. */
export function usageLabel(usage: ContextUsage): string {
  return usage.percent === null
    ? `≈${compactTokens(usage.used)} tokens`
    : `≈${usage.percent < 1 ? "<1" : Math.round(usage.percent)}%`;
}

/**
 * At most this many tokens per meter row, so a short chat still shows on a 1M window. 256Ki
 * splits the common windows (200k, 400k, 1M, 1Mi, 2M) into 1, 2, 4, 4 and 8 equal rows.
 */
const ROW_TOKENS = 262_144;

/**
 * The context meter as rows: a window of `length` tokens (more than 0) split into equal rows of
 * at most `ROW_TOKENS`, and for each row how much of it (0 to 100) each part fills, the parts
 * laid end to end in order. Tokens past the window are left out.
 */
export function meterRows<T extends { tokens: number }>(
  length: number,
  parts: readonly T[],
): { part: T; width: number }[][] {
  const count = Math.ceil(length / ROW_TOKENS);
  const size = length / count;
  return Array.from({ length: count }, (_, row) => {
    const start = row * size;
    const end = start + size;
    let at = 0;
    return parts.map((part) => {
      const from = at;
      at += part.tokens;
      return { part, width: (Math.max(0, Math.min(at, end) - Math.max(from, start)) / size) * 100 };
    });
  });
}
