import type { ProviderModel } from "./bindings/ProviderModel";
import type { SessionContext } from "./bindings/SessionContext";
import { compactTokens } from "./format";

export interface ContextUsage {
  /** System prompt, tool definitions and messages: what the next call will send. */
  used: number;
  /** The model's context window, when the catalog knows the model. */
  length: number | null;
  /** `used` as a share of `length`, 0 to 100 and over. */
  percent: number | null;
  /** What the window has left once the output reserve is set aside; never below 0. */
  free: number | null;
}

export function contextUsage(context: SessionContext, models: ProviderModel[] | null): ContextUsage {
  const used = context.system_prompt_tokens + context.tool_tokens + context.message_tokens;
  const length = models?.find((model) => model.id === context.model)?.context_length ?? null;
  return {
    used,
    length,
    percent: length === null || length === 0 ? null : (used / length) * 100,
    free: length === null ? null : Math.max(0, length - used - context.output_reserve_tokens),
  };
}

/** "≈9%", or the token count when the model's window isn't known. */
export function usageLabel(usage: ContextUsage): string {
  return usage.percent === null
    ? `≈${compactTokens(usage.used)} tokens`
    : `≈${usage.percent < 1 ? "<1" : Math.round(usage.percent)}%`;
}
