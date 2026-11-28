import {
  Bell,
  Bot,
  Building2,
  ChartColumn,
  KeyRound,
  ListChecks,
  Monitor,
  Palette as PaletteIcon,
  UserRound,
  Users,
  X,
} from "lucide-react";
import { useEffect, useRef } from "react";
import { AccountsSettings } from "./accounts-settings";
import type { User } from "./bindings/User";
import { DirectorSettings } from "./director-settings";
import { MachineSettings } from "./machine-settings";
import { ModelSettings } from "./model-settings";
import { OrgSettings } from "./org-settings";
import { UsageSettings } from "./usage-settings";
import { AccountSettings } from "./account-settings";
import { AppearanceSettings } from "./appearance-settings";
import { NotificationSettings } from "./notifications-settings";
import { ProviderSettings } from "./provider-settings";
import { ICON_SIZE } from "./icons";

export type SettingsTab =
  | "account"
  | "notifications"
  | "director"
  | "organizations"
  | "providers"
  | "models"
  | "usage"
  | "machines"
  | "appearance"
  | "accounts";

const TABS: { id: SettingsTab; label: string; icon: typeof UserRound }[] = [
  { id: "account", label: "Account", icon: UserRound },
  { id: "notifications", label: "Notifications", icon: Bell },
  { id: "director", label: "Director", icon: Bot },
  { id: "organizations", label: "Organizations", icon: Building2 },
  { id: "providers", label: "Providers", icon: KeyRound },
  { id: "models", label: "Models", icon: ListChecks },
  { id: "usage", label: "Usage", icon: ChartColumn },
  { id: "machines", label: "Machines", icon: Monitor },
  { id: "appearance", label: "Appearance", icon: PaletteIcon },
  // The server owner's alone (`serverOwner`).
  { id: "accounts", label: "All accounts", icon: Users },
];

/**
 * Settings, as a modal over whatever page is open: a native <dialog> shown with showModal(), so
 * focus stays inside, Esc closes it and the page behind is inert. Open while `tab` isn't null.
 * `serverOwner`: the account owns this server (`AuthState::server_owner`), so it sees Accounts.
 * `passkeys`: the domain passkeys work at, if the server offers them (`AuthState::passkeys`).
 */
export function SettingsDialog({
  user,
  serverOwner,
  passkeys,
  tab,
  onTab,
  onClose,
}: {
  user: User;
  serverOwner: boolean;
  passkeys: string | null;
  tab: SettingsTab | null;
  onTab: (tab: SettingsTab) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  // Where the last press began: a press that starts on the backdrop and ends there closes the
  // dialog, but a text selection dragged out of a field doesn't.
  const pressedBackdrop = useRef(false);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (tab !== null && !element.open) element.showModal();
    if (tab === null && element.open) element.close();
  }, [tab]);

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: Escape closes a dialog; a click here is on its backdrop
    <dialog
      ref={dialog}
      className="settings"
      aria-labelledby="settings-title"
      onClose={onClose}
      onPointerDown={(event) => {
        pressedBackdrop.current = event.target === event.currentTarget;
      }}
      onClick={(event) => {
        if (pressedBackdrop.current && event.target === event.currentTarget) event.currentTarget.close();
      }}
    >
      {tab !== null && (
        <div className="settings-frame">
          <header className="settings-head">
            <h2 id="settings-title">Settings</h2>
            <button type="button" className="icon-btn" aria-label="Close" onClick={() => dialog.current?.close()}>
              <X size={ICON_SIZE.menu} aria-hidden="true" />
            </button>
          </header>
          <nav className="settings-nav" aria-label="Settings sections">
            {TABS.filter((item) => item.id !== "accounts" || serverOwner).map((item) => {
              const Icon = item.icon;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-current={item.id === tab ? "page" : undefined}
                  onClick={() => onTab(item.id)}
                >
                  <Icon size={ICON_SIZE.menu} aria-hidden="true" />
                  {item.label}
                </button>
              );
            })}
          </nav>
          {/* Keyed, so each tab opens scrolled to its top. */}
          <div className="settings-panel" key={tab}>
            {tab === "account" && <AccountSettings user={user} serverOwner={serverOwner} passkeys={passkeys} />}
            {tab === "notifications" && <NotificationSettings />}
            {tab === "director" && <DirectorSettings />}
            {tab === "organizations" && <OrgSettings user={user} />}
            {tab === "providers" && <ProviderSettings />}
            {tab === "models" && <ModelSettings />}
            {tab === "usage" && <UsageSettings />}
            {tab === "machines" && <MachineSettings />}
            {tab === "appearance" && <AppearanceSettings />}
            {tab === "accounts" && serverOwner && <AccountsSettings user={user} />}
          </div>
        </div>
      )}
    </dialog>
  );
}

