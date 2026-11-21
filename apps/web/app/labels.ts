import type { AgentRole } from "./bindings/AgentRole";
import type { Session } from "./bindings/Session";
import type { ToolReview } from "./bindings/ToolReview";
import type { Verdict } from "./bindings/Verdict";
import { folderName } from "./folder-picker.ts";
import { formatDuration } from "./format.ts";

export const ROLE_NAMES: Record<AgentRole, string> = { foreman: "Director", manager: "Manager", worker: "Worker" };

/**
 * The project a chat you started manages: its first folder's name (`sessions::top_role`). Null
 * for the Director, which has no folder, and for a hire.
 */
export function projectName(session: Pick<Session, "role" | "parent_id" | "folders">): string | null {
  const folder = session.folders[0];
  return session.role === "manager" && session.parent_id === null && folder !== undefined ? folderName(folder) : null;
}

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
