import { useId, useMemo, useState, type FormEvent } from "react";
import { api, json } from "./api";
import type { NewSchedule } from "./bindings/NewSchedule";
import type { Schedule } from "./bindings/Schedule";
import type { ScheduleSpec } from "./bindings/ScheduleSpec";
import type { ScheduleUpdate } from "./bindings/ScheduleUpdate";
import { setupOf, specOf, useDraftView } from "./draft-setup";
import { FolderMenu } from "./folder-menu";
import { useAction } from "./load";
import { ModelMenu } from "./model-menu";
import { MAX_NAME, MAX_TEXT } from "./schedule-form";
import { clock, localToUtc, parseClock, utcToLocal } from "./schedule-time";

const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEKDAYS = 0b0011111;

/**
 * A schedule's form, for a new one (`schedule` null) or a change. The model, folder and team
 * pickers are the chat's own (`ModelMenu`, `FolderMenu`), driven by a view that is only this
 * form's choices (`draft-setup.ts`); days and time are shown in this device's time and saved in
 * UTC (`schedule-time.ts`). `done` closes it; `saved` runs once the daemon has taken the schedule.
 */
export function ScheduleEditor({
  schedule,
  done,
  saved,
}: {
  schedule: Schedule | null;
  done: () => void;
  saved: () => void;
}) {
  const id = useId();
  const start = useMemo(() => {
    if (schedule === null) return { days: WEEKDAYS, minute: 9 * 60 };
    return utcToLocal({ days: schedule.days, minute: schedule.minute });
  }, [schedule]);
  const [name, setName] = useState(schedule?.name ?? "");
  const [text, setText] = useState(schedule?.spec.text ?? "");
  const [days, setDays] = useState(start.days);
  const [time, setTime] = useState(clock(start.minute));
  const [autopilot, setAutopilot] = useState(schedule?.spec.autopilot ?? false);
  const { setup, view, teamId } = useDraftView(setupOf(schedule?.spec ?? null, schedule?.team_id ?? null), autopilot);
  const [problem, setProblem] = useState<string | null>(null);
  const action = useAction(saved);

  const minute = parseClock(time);
  const utc = minute === null ? null : localToUtc({ days, minute });

  async function submit(event: FormEvent) {
    event.preventDefault();
    const trimmed = name.trim();
    if (trimmed === "" || trimmed.length > MAX_NAME) return setProblem(`Name it, in up to ${MAX_NAME} characters.`);
    if (text.trim() === "") return setProblem("Write the message.");
    if (text.length > MAX_TEXT)
      return setProblem(`The message is over ${MAX_TEXT.toLocaleString("en-US")} characters.`);
    if (days === 0) return setProblem("Pick a day.");
    if (utc === null) return setProblem("Pick a time.");
    if (teamId === null) return setProblem("No team to run in.");
    setProblem(null);
    const spec: ScheduleSpec = {
      ...schedule?.spec,
      text,
      ...specOf(setup),
      autopilot,
    };
    const ok = await action.run(() => {
      if (schedule === null) {
        const body: NewSchedule = {
          name: trimmed,
          team_id: teamId,
          days: utc.days,
          minute: utc.minute,
          spec,
        };
        return api<Schedule>("/schedules", json("POST", body));
      }
      const body: ScheduleUpdate = { name: trimmed, team_id: teamId, days: utc.days, minute: utc.minute, spec };
      return api<Schedule>(`/schedules/${schedule.id}`, json("PATCH", body));
    });
    if (ok) done();
  }

  const toggleDay = (bit: number) => setDays((current) => current ^ (1 << bit));
  const error = problem ?? action.error;
  return (
    <form
      className="schedule-form stack wide"
      aria-label={schedule === null ? "New schedule" : "Edit schedule"}
      onSubmit={(event) => void submit(event)}
    >
      <label>
        Name
        <input value={name} maxLength={MAX_NAME} onChange={(event) => setName(event.target.value)} />
      </label>
      <label>
        Message
        <textarea rows={5} value={text} maxLength={MAX_TEXT} onChange={(event) => setText(event.target.value)} />
      </label>
      <fieldset className="schedule-days">
        <legend>Days</legend>
        <div className="row">
          {DAYS.map((day, bit) => (
            <button
              key={day}
              type="button"
              className={(days & (1 << bit)) !== 0 ? "primary" : undefined}
              aria-pressed={(days & (1 << bit)) !== 0}
              onClick={() => toggleDay(bit)}
            >
              {day}
            </button>
          ))}
        </div>
      </fieldset>
      <div>
        <label htmlFor={`${id}-time`}>Time</label>
        <input id={`${id}-time`} type="time" value={time} required onChange={(event) => setTime(event.target.value)} />
        {utc !== null && (
          <p className="muted small">
            {time} your time ({clock(utc.minute)} UTC)
          </p>
        )}
        <p className="muted small">Runs move an hour when daylight saving changes.</p>
      </div>
      <div className="config-chips" role="group" aria-label="Model, folders and team">
        <FolderMenu view={view} />
        <ModelMenu view={view} />
      </div>
      <label className="check">
        <input type="checkbox" checked={autopilot} onChange={(event) => setAutopilot(event.target.checked)} />
        Autopilot
      </label>
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      <div className="row">
        <button type="submit" className="primary" disabled={action.pending}>
          {action.pending ? "Saving…" : "Save"}
        </button>
        <button type="button" disabled={action.pending} onClick={done}>
          Cancel
        </button>
      </div>
    </form>
  );
}
