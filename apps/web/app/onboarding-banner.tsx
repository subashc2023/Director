import { KeyRound, Monitor } from "lucide-react";
import { useState } from "react";
import { ICON_SIZE } from "./icons";
import { onboardingBanner } from "./onboarding";
import { providerReady, useCatalogs, usePage, type ChatView } from "./shell-state";

/** Where the machine banner's Not now is kept, on this device. */
const HIDDEN = "director.machineBanner";

function hidden(): boolean {
  try {
    return localStorage.getItem(HIDDEN) === "hidden";
  } catch {
    return false;
  }
}

function hide() {
  try {
    localStorage.setItem(HIDDEN, "hidden");
  } catch {
    // Storage blocked: it shows again next time.
  }
}

/**
 * Over an empty draft: Add a key or a machine while the draft's team has nothing to run a model
 * on, then Add a machine while the account has none (`onboarding.ts` decides). A team member who
 * can't add its keys is told to ask, as the composer's No key does.
 */
export function OnboardingBanner({ view }: { view: ChatView }) {
  const { providers, machines, modelMachines, teams } = useCatalogs();
  const { setSettings } = usePage();
  const [closed, setClosed] = useState(hidden);
  if (providers.status !== "ready" || machines.status !== "ready" || modelMachines.status !== "ready") return null;
  const banner = onboardingBanner({
    keyReady: providers.data.some(providerReady),
    machineModels: modelMachines.data.some((machine) => machine.offers_models),
    machines: machines.data.machines.length,
    machineHidden: closed,
  });
  if (banner === null) return null;
  const manages = (teams.status === "ready" ? teams.data : []).find((t) => t.id === view.teamId)?.manages ?? true;
  // The first action is the accent's: Add a key when there's no supply and keys are yours to add.
  const addMachine = (
    <button
      type="button"
      className={banner === "machine" || !manages ? "primary" : undefined}
      onClick={() => setSettings("machines")}
    >
      Add a machine
    </button>
  );
  if (banner === "machine") {
    return (
      <section className="onboarding" aria-label="Add a machine">
        <Monitor size={ICON_SIZE.bar} className="onboarding-icon" aria-hidden="true" />
        <div className="onboarding-text">
          <strong>Bring your own machines</strong>
          <span className="muted">Agents work in your files, and spread jobs across your computers and VMs.</span>
        </div>
        <div className="onboarding-actions">
          {addMachine}
          <button
            type="button"
            className="link"
            onClick={() => {
              hide();
              setClosed(true);
            }}
          >
            Not now
          </button>
        </div>
      </section>
    );
  }
  return (
    <section className="onboarding" aria-label="Add a model source">
      <KeyRound size={ICON_SIZE.bar} className="onboarding-icon" aria-hidden="true" />
      <div className="onboarding-text">
        <strong>No models yet</strong>
        <span className="muted">
          {manages
            ? "Add an API key, or a machine that runs local models."
            : "Ask an owner or admin for a key, or add a machine that runs local models."}
        </span>
      </div>
      <div className="onboarding-actions">
        {manages && (
          <button type="button" className="primary" onClick={() => setSettings("providers")}>
            Add a key
          </button>
        )}
        {addMachine}
      </div>
    </section>
  );
}
