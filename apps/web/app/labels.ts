import type { AgentRole } from "./bindings/AgentRole";
import type { ToolReview } from "./bindings/ToolReview";
import type { Verdict } from "./bindings/Verdict";
import { formatDuration } from "./format";

export const ROLE_NAMES: Record<AgentRole, string> = { foreman: "Director", manager: "Manager", worker: "Worker" };

const VERDICT_WORDS: Record<Verdict, string> = { allow: "allowed", deny: "denied", ask_user: "left to you" };

/** A review in a few words: "Reviewed · allowed · low risk · 180 ms". */
export function reviewLabel(review: ToolReview): string {
  switch (review.stage) {
    case "rule":
      return "Denied by the sentinel's rules";
    case "allowance":
      return "Run anyway: allowed by you";
    case "unreviewed":
      return "Not reviewed: left to you";
    case "screen":
    case "review": {
      const parts = [review.stage === "review" ? "Reviewed" : "Screened", VERDICT_WORDS[review.verdict]];
      if (review.risk !== null) parts.push(`${review.risk} risk`);
      parts.push(formatDuration(review.ms));
      return parts.join(" · ");
    }
  }
}
