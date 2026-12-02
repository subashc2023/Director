import { api } from "./api";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { Session } from "./bindings/Session";
import type { SessionState } from "./bindings/SessionState";

/**
 * Continue in my chat (`plans/chat-sharing.md`, Phase 2): a chat someone shared with you, as a
 * Markdown file for a new chat of your own. It holds what was said, its owner's messages and the
 * replies' text, with the tool calls, their results and the thinking left out.
 */

/** Who wrote a reply in a chat of `role`. */
const REPLIER: Record<NonNullable<Session["role"]>, string> = {
  foreman: "Director",
  manager: "Manager",
  worker: "Worker",
};

/** The Markdown of `entries` of chat `session`, shared by `session.shared_by`. */
export function chatMarkdown(session: Session, entries: readonly ChatEntry[]): string {
  const owner = session.shared_by ?? "Owner";
  const replier = session.role === null ? "Assistant" : REPLIER[session.role];
  const parts = [`# ${session.title}`, `Shared by ${owner}. Tool calls and their results are left out.`];
  for (const entry of entries) {
    if (entry.kind === "user") {
      const who = entry.from === null ? owner : "Agent";
      const files = entry.files.length === 0 ? "" : `\n\n_Files: ${entry.files.map((f) => f.name).join(", ")}_`;
      parts.push(`**${who}:** ${entry.text}${files}`);
    } else if (entry.kind === "assistant" && entry.text !== null && entry.text.trim() !== "") {
      parts.push(`**${replier}:** ${entry.text}`);
    }
  }
  return `${parts.join("\n\n")}\n`;
}

/** A file name for chat `title`: its letters, digits, spaces and dashes, else "chat". */
export function markdownName(title: string): string {
  const name = title.replace(/[^\p{L}\p{N} _-]+/gu, "").trim();
  return `${name === "" ? "chat" : name}.md`;
}

/**
 * Chat `session` as a Markdown file: `entries`, the ones on screen, with the pages above them read
 * first while `hasOlder` says there are some.
 */
export async function chatFile(session: Session, entries: readonly ChatEntry[], hasOlder: boolean): Promise<File> {
  let all = [...entries];
  let older = hasOlder;
  while (older && all.length > 0) {
    const first = all[0]?.id ?? 0;
    const page = await api<SessionState>(`/sessions/${session.id}?before=${first}`);
    all = [...page.entries.filter((entry) => entry.id < first), ...all];
    older = page.has_older && page.entries.length > 0;
  }
  return new File([chatMarkdown(session, all)], markdownName(session.title), { type: "text/markdown" });
}
