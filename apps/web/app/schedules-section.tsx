import { useState } from "react";
import { Link, useNavigate } from "react-router";
import { api, json } from "./api";
import type { NewSessionReply } from "./bindings/NewSessionReply";
import type { Schedule } from "./bindings/Schedule";
import type { ScheduleUpdate } from "./bindings/ScheduleUpdate";
import { confirmDialog } from "./dialogs";
import { timeAgo } from "./format";
import { Loaded, useAction, useLoad } from "./load";
import { formatUsd } from "./money";
import { clock, daysLabel, timeUntil, utcToLocal } from "./schedule-time";
import { useChatList } from "./shell-state";
import { ScheduleEditor } from "./schedule-editor";
import { Switch } from "./switch";

/**
 * The account's schedules (`GET /api/schedules`): one row each, with when it runs in this
 * device's time, the next run, the last, its budget a run, an on/off switch, Run now, and Delete.
 * `tick` makes it read again, as the Agents page does when its chats change.
 */
export function SchedulesSection({ tick }: { tick: number }) {
  const [schedules, reload] = useLoad<Schedule[]>("/schedules", String(tick));
  /** The form's schedule: "new" for a new one, null while it is closed. */
  const [editing, setEditing] = useState<Schedule | "new" | null>(null);
  return (
    <section>
      <h2>Schedules</h2>
      {editing === null && (
        <button type="button" onClick={() => setEditing("new")}>
          New schedule
        </button>
      )}
      {editing === "new" && <ScheduleEditor schedule={null} done={() => setEditing(null)} saved={reload} />}
      <Loaded what="the schedules" state={schedules} retry={reload} />
      {schedules.status === "ready" && schedules.data.length === 0 && <p className="muted">No schedules yet.</p>}
      {schedules.status === "ready" && schedules.data.length > 0 && (
        <ul className="schedule-list">
          {schedules.data.map((schedule) =>
            editing !== null && editing !== "new" && editing.id === schedule.id ? (
              <li key={schedule.id}>
                <ScheduleEditor schedule={schedule} done={() => setEditing(null)} saved={reload} />
              </li>
            ) : (
              <ScheduleRow key={schedule.id} schedule={schedule} changed={reload} edit={() => setEditing(schedule)} />
            ),
          )}
        </ul>
      )}
    </section>
  );
}

/** When a schedule runs, in this device's time: "Weekdays 02:00". */
export function whenLabel(schedule: Schedule): string {
  const local = utcToLocal({ days: schedule.days, minute: schedule.minute });
  return `${daysLabel(local.days)} ${clock(local.minute)}`;
}

/** The last run: when, and for a skipped or failed one why; a link to its chat while that exists. */
function LastRun({ schedule }: { schedule: Schedule }) {
  if (schedule.last_run_at === null) return <span className="muted">Not run yet</span>;
  const ago = timeAgo(schedule.last_run_at);
  const reason = schedule.last_reason === null ? "" : `: ${schedule.last_reason}`;
  const text =
    schedule.last_outcome === "skipped"
      ? `Skipped${reason}`
      : schedule.last_outcome === "failed"
        ? `Didn't run${reason}`
        : `Ran ${ago}`;
  const title = new Date(schedule.last_run_at).toLocaleString();
  return schedule.last_session_id === null ? (
    <span title={title}>{text}</span>
  ) : (
    <Link to={`/chat/${schedule.last_session_id}`} title={title}>
      {text}
    </Link>
  );
}

function ScheduleRow({ schedule, changed, edit }: { schedule: Schedule; changed: () => void; edit: () => void }) {
  const navigate = useNavigate();
  const { refreshSessions } = useChatList();
  const action = useAction(changed);

  async function toggle(enabled: boolean) {
    const update: ScheduleUpdate = { enabled };
    await action.run(() => api<Schedule>(`/schedules/${schedule.id}`, json("PATCH", update)));
  }

  async function runNow() {
    let chat: number | null = null;
    const ok = await action.run(async () => {
      const reply = await api<NewSessionReply>(`/schedules/${schedule.id}/run`, { method: "POST" });
      chat = reply.session.id;
    });
    if (ok && chat !== null) {
      refreshSessions();
      void navigate(`/chat/${chat}`);
    }
  }

  async function remove() {
    const question = {
      message: `Delete the schedule “${schedule.name}”? Its past runs stay.`,
      action: "Delete",
      danger: true,
    };
    if (!(await confirmDialog(question))) return;
    await action.run(() => api<void>(`/schedules/${schedule.id}`, { method: "DELETE" }));
  }

  return (
    <li className="schedule-row" aria-label={schedule.name}>
      <div className="schedule-head">
        <span className="schedule-name">{schedule.name}</span>
        <Switch checked={schedule.enabled} disabled={action.pending} onChange={(on) => void toggle(on)}>
          {schedule.enabled ? "On" : "Off"}
        </Switch>
      </div>
      <div className="small">
        {whenLabel(schedule)} ·{" "}
        {schedule.next_run_at === null ? (
          <span className="muted">Off</span>
        ) : (
          <span title={new Date(schedule.next_run_at).toLocaleString()}>Next {timeUntil(schedule.next_run_at)}</span>
        )}
      </div>
      <div className="small">
        <LastRun schedule={schedule} /> · <span className="muted">{formatUsd(schedule.budget)} a run</span>
      </div>
      {action.error && (
        <p role="alert" className="error small">
          {action.error}
        </p>
      )}
      <div className="row schedule-actions">
        <button type="button" disabled={action.pending} onClick={() => void runNow()}>
          Run now
        </button>
        <button type="button" disabled={action.pending} onClick={edit}>
          Edit
        </button>
        <button type="button" className="danger" disabled={action.pending} onClick={() => void remove()}>
          Delete
        </button>
      </div>
    </li>
  );
}
