import { useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { api, json } from "./api";
import type { Effort } from "./bindings/Effort";
import type { NewSchedule } from "./bindings/NewSchedule";
import type { Schedule } from "./bindings/Schedule";
import type { ScheduleSpec } from "./bindings/ScheduleSpec";
import type { ScheduleUpdate } from "./bindings/ScheduleUpdate";
import { FolderMenu } from "./folder-menu";
import { useAction } from "./load";
import { ModelMenu } from "./model-menu";
import { formatUsd } from "./money";
import { dollarsText, MAX_NAME, MAX_TEXT, monthlyMost, parseDollars } from "./schedule-form";
import { clock, localToUtc, parseClock, utcToLocal } from "./schedule-time";
import { useOpenChat, useCatalogs, type ChatView, type ConfigPatch } from "./shell-state";

const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEKDAYS = 0b0011111;
const NONE: string[] = [];

/** What the model, folder and team pickers set: the fields of a chat's setup that a schedule keeps. */
interface Setup {
  provider: string | null;
  model: string | null;
  modelMachineId: number | null;
  effort: Effort | null;
  maxOutputTokens: number | null;
  folders: string[];
  machineId: number | null;
  teamId: number | null;
}

/**
 * A schedule's form, for a new one (`schedule` null) or a change. The model, folder and team
 * pickers are the chat's own (`ModelMenu`, `FolderMenu`), driven by a view that is only this
 * form's choices; days and time are shown in this device's time and saved in UTC
 * (`schedule-time.ts`). `done` closes it; `saved` runs once the daemon has taken the schedule.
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
  const { setView } = useOpenChat();
  const { defaults, teams, director } = useCatalogs();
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
  const [budgetText, setBudgetText] = useState<string | null>(schedule === null ? null : dollarsText(schedule.budget));
  const [setup, setSetup] = useState<Setup>({
    provider: schedule?.spec.provider ?? null,
    model: schedule?.spec.model ?? null,
    modelMachineId: schedule?.spec.model_machine_id ?? null,
    effort: schedule?.spec.effort ?? null,
    maxOutputTokens: schedule?.spec.max_output_tokens ?? null,
    folders: schedule?.spec.folders ?? NONE,
    machineId: schedule?.spec.machine_id ?? null,
    teamId: schedule?.team_id ?? null,
  });
  const [problem, setProblem] = useState<string | null>(null);
  const action = useAction(saved);

  const usable = teams.status === "ready" ? teams.data : [];
  const teamId = setup.teamId ?? usable[0]?.id ?? null;
  const shown = defaults.status === "ready" ? defaults.data : null;
  const allowance = director.settings.status === "ready" ? director.settings.data.allowance : null;

  const view = useMemo<ChatView>(
    () => ({
      session: null,
      provider: setup.provider ?? shown?.provider ?? null,
      model: setup.model ?? shown?.model ?? null,
      modelMachineId: setup.modelMachineId,
      effort: setup.effort,
      hiddenToolsets: NONE,
      toolPolicies: {},
      sharedTools: false,
      memory: true,
      setMemory: null,
      autopilot,
      setAutopilot: null,
      lockedToolsets: NONE,
      folders: setup.folders,
      machineId: setup.machineId,
      teamId,
      running: false,
      lastEntryId: 0,
      configError: null,
      setConfig: (patch: ConfigPatch) =>
        setSetup((current) => ({
          ...current,
          // Another machine's folders mean nothing here, as on the daemon.
          ...(patch.machineId !== undefined && patch.machineId !== current.machineId ? { folders: [] } : {}),
          ...(patch.provider !== undefined ? { provider: patch.provider } : {}),
          ...(patch.model !== undefined ? { model: patch.model } : {}),
          ...(patch.modelMachineId !== undefined ? { modelMachineId: patch.modelMachineId } : {}),
          ...(patch.effort !== undefined ? { effort: patch.effort } : {}),
          ...(patch.maxOutputTokens !== undefined ? { maxOutputTokens: patch.maxOutputTokens } : {}),
          ...(patch.folders !== undefined ? { folders: patch.folders } : {}),
          ...(patch.machineId !== undefined ? { machineId: patch.machineId } : {}),
          ...(patch.teamId !== undefined ? { teamId: patch.teamId } : {}),
        })),
      compact: () => {},
    }),
    [setup, shown, autopilot, teamId],
  );
  // The pickers read their lists from the shell's open chat, so the form is the open one while it is up.
  useEffect(() => {
    setView(view);
    return () => setView(null);
  }, [view, setView]);

  const minute = parseClock(time);
  const budget = budgetText === null ? (allowance ?? schedule?.budget ?? null) : parseDollars(budgetText);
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
    if (budgetText !== null && budget === null) return setProblem("Budget: an amount above $0.");
    if (teamId === null) return setProblem("No team to run in.");
    setProblem(null);
    const spec: ScheduleSpec = {
      ...schedule?.spec,
      text,
      provider: setup.provider,
      model: setup.model,
      model_machine_id: setup.modelMachineId,
      effort: setup.effort,
      max_output_tokens: setup.maxOutputTokens,
      folders: setup.folders,
      machine_id: setup.machineId,
      autopilot,
    };
    const ok = await action.run(() => {
      if (schedule === null) {
        const body: NewSchedule = {
          name: trimmed,
          team_id: teamId,
          days: utc.days,
          minute: utc.minute,
          budget: budgetText === null ? null : budget,
          spec,
        };
        return api<Schedule>("/schedules", json("POST", body));
      }
      const body: ScheduleUpdate = { name: trimmed, team_id: teamId, days: utc.days, minute: utc.minute, spec };
      if (budget !== null) body.budget = budget;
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
      <div>
        <label htmlFor={`${id}-budget`}>Budget per run, in dollars</label>
        <input
          id={`${id}-budget`}
          inputMode="decimal"
          value={budgetText ?? (allowance === null ? "" : dollarsText(allowance))}
          onChange={(event) => setBudgetText(event.target.value)}
        />
        {budget !== null && days !== 0 && (
          <p className="muted small">Up to {formatUsd(monthlyMost(budget, days))} a month</p>
        )}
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
