import type { PromptPiece } from "./bindings/PromptPiece";
import type { PromptView } from "./bindings/PromptView";

/** The Prompt tab showing `kind` (`director` or an agent type) of `team`. */
export function promptHref(kind: string, team: number | null): string {
  const query = new URLSearchParams({ kind });
  if (team !== null) query.set("team", String(team));
  return `/prompt?${query}`;
}

/** Tokens in `chars` characters, by the rule of thumb of four to a token (see `plans/prompt-layers.md`). */
export function approxTokens(chars: number): number {
  return Math.round(chars / 4);
}

/** "1,900": a token count rounded to the hundred (to the ten under a thousand), for "about". */
function roughly(tokens: number): string {
  const step = tokens >= 1000 ? 100 : 10;
  return (Math.round(tokens / step) * step).toLocaleString("en-US");
}

/** "≈ 1,900 tokens before tools; tools ≈ 7,100": the sizes every call of this kind sends first. */
export function sizeLine(view: Pick<PromptView, "fixed" | "yours" | "tool_chars">): string {
  const prompt = approxTokens(view.fixed.chars + view.yours.chars);
  return `≈ ${roughly(prompt)} tokens before tools; tools ≈ ${roughly(approxTokens(view.tool_chars))}`;
}

/**
 * Who writes a piece of your part: you, or the Director (`notes::Note`: agents and soul are the
 * user's, and the Director's changes to them ask first; the machines' About lines are yours).
 */
export function writer(piece: Pick<PromptPiece, "source" | "label">): "You" | "Director" {
  if (piece.source === "note" && !["agents", "soul"].includes(piece.label)) return "Director";
  return "You";
}

/** "1,200 / 6,000", or "empty" for a note not written yet. */
export function sizeOf(piece: Pick<PromptPiece, "chars" | "cap">): string {
  if (piece.chars === 0) return "empty";
  const chars = piece.chars.toLocaleString("en-US");
  return piece.cap === null ? chars : `${chars} / ${piece.cap.toLocaleString("en-US")}`;
}
