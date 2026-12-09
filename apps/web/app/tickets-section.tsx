import { useEffect, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router";
import { api } from "./api";
import type { Ticket } from "./bindings/Ticket";
import type { TicketState } from "./bindings/TicketState";
import { timeAgo } from "./format";
import { Loaded, useAction, useLoad } from "./load";
import { Markdown } from "./markdown-view";
import { useCatalogs } from "./shell-state";
import { PRIORITIES, TicketEditor } from "./ticket-editor";

/** How often the list reads again while it is open: tickets start and end on their own. */
const REFRESH_MS = 30_000;
/** The longest result shown whole; a longer one, or one of several lines, folds. */
const SHORT_RESULT = 160;
/** How many ended tickets show before the rest fold. */
const ENDED_SHOWN = 5;

const STATES: Record<TicketState, string> = {
  waiting: "Waiting",
  running: "Running",
  done: "Done",
  failed: "Failed",
  dropped: "Dropped",
};

/**
 * What "Save as ticket" sends the Agents page with, as the location's state: the add form opens
 * with `text` as the brief.
 */
export function ticketDraft(text: string): { ticketBrief: string } {
  return { ticketBrief: text };
}

function briefOf(state: unknown): string | null {
  if (typeof state !== "object" || state === null || !("ticketBrief" in state)) return null;
  return typeof state.ticketBrief === "string" ? state.ticketBrief : null;
}

/** Whether a ticket is still to run or running: those come first, the daemon's order. */
const open = (ticket: Ticket) => ticket.state === "waiting" || ticket.state === "running";

/**
 * The account's tickets (`GET /api/tickets`): those waiting and running first, with Drop on a
 * waiting one, then those that ended, newest first, with their result; past `ENDED_SHOWN` they
 * fold. `tick` makes it read again, as the Agents page does when its chats change; it also reads
 * every `REFRESH_MS` while it is up. Add ticket opens the form (`ticket-editor.tsx`), as does
 * arriving with a `ticketDraft`.
 */
export function TicketsSection({ tick }: { tick: number }) {
  const [tickets, reload] = useLoad<Ticket[]>("/tickets", String(tick));
  /** The open form's brief, and a count that makes each opening a new form; null while closed. */
  const [adding, setAdding] = useState<{ brief: string; n: number } | null>(null);
  const location = useLocation();
  const navigate = useNavigate();
  useEffect(() => {
    const timer = window.setInterval(reload, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [reload]);
  // A draft opens the form once: the state is taken off the history entry, so Back doesn't again.
  useEffect(() => {
    const brief = briefOf(location.state);
    if (brief === null) return;
    setAdding((open) => ({ brief, n: (open?.n ?? 0) + 1 }));
    void navigate(location.pathname, { replace: true, state: null });
  }, [location.state, location.pathname, navigate]);
  const all = tickets.status === "ready" ? tickets.data : [];
  const current = all.filter(open);
  const ended = all.filter((ticket) => !open(ticket));
  const list = (shown: Ticket[]) => (
    <ul className="schedule-list">
      {shown.map((ticket) => (
        <TicketRow key={ticket.id} ticket={ticket} changed={reload} />
      ))}
    </ul>
  );
  return (
    <section>
      <h2>Tickets</h2>
      {adding === null ? (
        <button type="button" onClick={() => setAdding({ brief: "", n: 0 })}>
          Add ticket
        </button>
      ) : (
        <TicketEditor key={adding.n} brief={adding.brief} done={() => setAdding(null)} saved={reload} />
      )}
      <Loaded what="the tickets" state={tickets} retry={reload} />
      {tickets.status === "ready" && all.length === 0 && <p className="muted">No tickets yet.</p>}
      {current.length > 0 && list(current)}
      {ended.length > 0 && (
        <>
          <h3 className="muted small">Ended</h3>
          {list(ended.slice(0, ENDED_SHOWN))}
          {ended.length > ENDED_SHOWN && (
            <details className="archived-cards">
              <summary>{ended.length - ENDED_SHOWN} more</summary>
              {list(ended.slice(ENDED_SHOWN))}
            </details>
          )}
        </>
      )}
    </section>
  );
}

/** When a ticket last moved: added, started or ended. */
function whenLabel(ticket: Ticket): string {
  if (ticket.ended_at !== null) return `ended ${timeAgo(ticket.ended_at)}`;
  if (ticket.started_at !== null) return `started ${timeAgo(ticket.started_at)}`;
  return `added ${timeAgo(ticket.created_at)}`;
}

function TicketRow({ ticket, changed }: { ticket: Ticket; changed: () => void }) {
  const { machines } = useCatalogs();
  const action = useAction(changed);
  const machineId = ticket.spec.machine_id ?? null;
  const machine =
    machineId === null || machines.status !== "ready"
      ? null
      : (machines.data.machines.find((m) => m.id === machineId)?.name ?? `Machine ${machineId}`);
  const state = ticket.needs_you ? "Needs you" : STATES[ticket.state];
  const meta = [
    PRIORITIES[ticket.priority],
    machine,
    ticket.added_by === null ? null : "by an agent",
    whenLabel(ticket),
  ].filter((part) => part !== null);

  return (
    <li className="schedule-row" aria-label={ticket.title}>
      <div className="schedule-head">
        <span className="schedule-name">{ticket.title}</span>
        <span className={ticket.needs_you ? "tag needs-you" : "tag"}>{state}</span>
      </div>
      <div className="muted small">{meta.join(" · ")}</div>
      {ticket.result !== null && <Result text={ticket.result} />}
      {action.error && (
        <p role="alert" className="error small">
          {action.error}
        </p>
      )}
      {(ticket.session_id !== null || ticket.state === "waiting") && (
        <div className="row schedule-actions">
          {ticket.session_id !== null && <Link to={`/chat/${ticket.session_id}`}>Open chat</Link>}
          {ticket.state === "waiting" && (
            <button
              type="button"
              className="danger"
              disabled={action.pending}
              onClick={() => void action.run(() => api<void>(`/tickets/${ticket.id}`, { method: "DELETE" }))}
            >
              Drop
            </button>
          )}
        </div>
      )}
    </li>
  );
}

/** A ticket's answer, or why it failed: whole when short, else its first line, unfolding to all of it. */
function Result({ text }: { text: string }) {
  const first = text.split("\n", 1)[0] ?? "";
  if (text.length <= SHORT_RESULT && first === text) return <div className="small">{text}</div>;
  const shown = first.length > SHORT_RESULT ? `${first.slice(0, SHORT_RESULT)}…` : first;
  return (
    <details className="ticket-result small">
      <summary>{shown}</summary>
      <div className="md">
        <Markdown text={text} />
      </div>
    </details>
  );
}
