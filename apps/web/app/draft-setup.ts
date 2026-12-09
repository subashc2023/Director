import { useEffect, useMemo, useState } from "react";
import type { Effort } from "./bindings/Effort";
import type { ScheduleSpec } from "./bindings/ScheduleSpec";
import { type ChatView, type ConfigPatch, useCatalogs, useOpenChat } from "./shell-state";

const NONE: string[] = [];

/** What the model, folder and team pickers set: the fields of a chat's setup that a schedule or ticket keeps. */
export interface Setup {
  provider: string | null;
  model: string | null;
  modelMachineId: number | null;
  effort: Effort | null;
  maxOutputTokens: number | null;
  folders: string[];
  machineId: number | null;
  teamId: number | null;
}

/** The setup a saved request starts the form with; none: the defaults. */
export function setupOf(spec: ScheduleSpec | null, teamId: number | null): Setup {
  return {
    provider: spec?.provider ?? null,
    model: spec?.model ?? null,
    modelMachineId: spec?.model_machine_id ?? null,
    effort: spec?.effort ?? null,
    maxOutputTokens: spec?.max_output_tokens ?? null,
    folders: spec?.folders ?? NONE,
    machineId: spec?.machine_id ?? null,
    teamId,
  };
}

/** The request's fields that `setup` sets. */
export function specOf(setup: Setup) {
  return {
    provider: setup.provider,
    model: setup.model,
    model_machine_id: setup.modelMachineId,
    effort: setup.effort,
    max_output_tokens: setup.maxOutputTokens,
    folders: setup.folders,
    machine_id: setup.machineId,
  } satisfies Omit<ScheduleSpec, "text">;
}

/**
 * A form's setup, starting at `start`, and the view the chat's own pickers (`ModelMenu`,
 * `FolderMenu`) take: one that is only this form's choices. The pickers read their lists from the
 * shell's open chat, so the form is the open one while it is up. `teamId` is the setup's team, or
 * the first the account may use.
 */
export function useDraftView(start: Setup, autopilot: boolean) {
  const { setView } = useOpenChat();
  const { defaults, teams } = useCatalogs();
  const [setup, setSetup] = useState<Setup>(start);
  const usable = teams.status === "ready" ? teams.data : [];
  const teamId = setup.teamId ?? usable[0]?.id ?? null;
  const shown = defaults.status === "ready" ? defaults.data : null;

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
  useEffect(() => {
    setView(view);
    return () => setView(null);
  }, [view, setView]);
  return { setup, view, teamId };
}
