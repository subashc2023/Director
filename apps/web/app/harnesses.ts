// Claude Code and Codex as workers on your machines (plans/subscription-workers.md): what the
// web needs to show a harness chat. Its models come from its machine's report, not a provider's
// list.
import type { Effort } from "./bindings/Effort";
import type { HarnessKind } from "./bindings/HarnessKind";
import type { MachineList } from "./bindings/MachineList";
import type { ProviderModels } from "./bindings/ProviderModels";
import type { Loadable } from "./load";

/** What each coding CLI a machine offers is called (`director-machine harness add`). */
export const HARNESS_LABELS: Record<HarnessKind, string> = { claude: "Claude Code", codex: "Codex" };

/** The harness a provider id names (`providers::harness_of`), if it names one. */
export function harnessOf(provider: string | null | undefined): HarnessKind | undefined {
  if (provider === "claude-code") return "claude";
  if (provider === "codex") return "codex";
  return undefined;
}

const EFFORTS: readonly string[] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/** The models harness `kind` offers on machine `machineId`, as its last report listed them. */
export function harnessModels(
  machines: Loadable<MachineList>,
  machineId: number | null,
  kind: HarnessKind,
): Loadable<ProviderModels> {
  if (machines.status !== "ready") return machines;
  const report = machines.data.machines
    .find((machine) => machine.id === machineId)
    ?.harnesses.find((harness) => harness.kind === kind);
  if (report === undefined) {
    return { status: "error", message: `${HARNESS_LABELS[kind]} isn't offered on this chat's machine` };
  }
  const models = report.models.map((model) => ({
    id: model.id,
    name: model.label === "" ? model.id : model.label,
    group: null,
    family: "",
    context_length: null,
    max_output_tokens: null,
    prices: null,
    supports_tools: true,
    priced_as: null,
    efforts: model.efforts.filter((effort): effort is Effort => EFFORTS.includes(effort)),
    default_effort: null,
    // A harness chat takes text only (`inference::reads_of`).
    reads: { images: false, pdfs: false },
  }));
  return { status: "ready", data: { models, prices_error: null } };
}
