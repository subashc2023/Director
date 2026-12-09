import { useState, type FormEvent } from "react";
import { api, json } from "./api";
import type { NewTicket } from "./bindings/NewTicket";
import type { Ticket } from "./bindings/Ticket";
import type { TicketPriority } from "./bindings/TicketPriority";
import { setupOf, specOf, useDraftView } from "./draft-setup";
import { FolderMenu } from "./folder-menu";
import { useAction } from "./load";
import { ModelMenu } from "./model-menu";
import { MAX_NAME, MAX_TEXT } from "./schedule-form";
import { Segmented } from "./segmented";

export const PRIORITIES: Record<TicketPriority, string> = { now: "Now", soon: "Soon", whenever: "Whenever" };
const PRIORITY_OPTIONS = (Object.keys(PRIORITIES) as TicketPriority[]).map((id) => ({ id, label: PRIORITIES[id] }));

/** A title from a brief: its first line, when that is short enough to be one. */
function titleOf(brief: string): string {
  const first = brief.trim().split("\n", 1)[0]?.trim() ?? "";
  return first.length <= MAX_NAME ? first : "";
}

/**
 * A new ticket's form (`POST /api/tickets`): its title, its brief (starting at `brief`), its
 * priority, and where it works and on which model, with the chat's own pickers as the schedule
 * form has them (`draft-setup.ts`). `done` closes it; `saved` runs once the daemon has taken it.
 */
export function TicketEditor({ brief, done, saved }: { brief: string; done: () => void; saved: () => void }) {
  const [title, setTitle] = useState(() => titleOf(brief));
  const [text, setText] = useState(brief);
  const [priority, setPriority] = useState<TicketPriority>("soon");
  const { setup, view, teamId } = useDraftView(setupOf(null, null), false);
  const [problem, setProblem] = useState<string | null>(null);
  const action = useAction(saved);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const trimmed = title.trim();
    if (trimmed === "" || trimmed.length > MAX_NAME) return setProblem(`Name it, in up to ${MAX_NAME} characters.`);
    if (text.trim() === "") return setProblem("Write the brief.");
    if (text.length > MAX_TEXT) return setProblem(`The brief is over ${MAX_TEXT.toLocaleString("en-US")} characters.`);
    setProblem(null);
    const body: NewTicket = {
      title: trimmed,
      priority,
      ...(teamId === null ? {} : { team_id: teamId }),
      spec: { text, ...specOf(setup) },
    };
    if (await action.run(() => api<Ticket>("/tickets", json("POST", body)))) done();
  }

  const error = problem ?? action.error;
  return (
    <form className="schedule-form stack wide" aria-label="New ticket" onSubmit={(event) => void submit(event)}>
      <label>
        Title
        <input value={title} maxLength={MAX_NAME} autoFocus onChange={(event) => setTitle(event.target.value)} />
      </label>
      <label>
        Brief
        <textarea rows={5} value={text} maxLength={MAX_TEXT} onChange={(event) => setText(event.target.value)} />
      </label>
      <Segmented label="Priority" options={PRIORITY_OPTIONS} value={priority} onChange={setPriority} />
      <div className="config-chips" role="group" aria-label="Model, folders and team">
        <FolderMenu view={view} />
        <ModelMenu view={view} />
      </div>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      <div className="row">
        <button type="submit" className="primary" disabled={action.pending}>
          {action.pending ? "Adding…" : "Add"}
        </button>
        <button type="button" disabled={action.pending} onClick={done}>
          Cancel
        </button>
      </div>
    </form>
  );
}
