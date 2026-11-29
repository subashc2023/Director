import {
  Bell,
  Bot,
  Building2,
  ChartColumn,
  ChevronLeft,
  ChevronRight,
  KeyRound,
  ListChecks,
  LockKeyhole,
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
import { ProfileSettings, SecuritySettings } from "./account-settings";
import { AppearanceSettings } from "./appearance-settings";
import { NotificationSettings } from "./notifications-settings";
import { ProviderSettings } from "./provider-settings";
import { ICON_SIZE } from "./icons";

export type SettingsTab =
  | "profile"
  | "security"
  | "notifications"
  | "appearance"
  | "director"
  | "models"
  | "machines"
  | "organizations"
  | "providers"
  | "usage"
  | "accounts";

/** What the dialog shows: a page, or "index", the list of pages on a phone and Profile on a wider screen. */
export type SettingsView = SettingsTab | "index";

interface Page {
  id: SettingsTab;
  label: string;
  icon: typeof UserRound;
  /** Under the page's name: what its settings apply to. */
  scope: string;
}

/** The pages, grouped by whose settings they are (`plans/settings-overhaul.md`). */
const GROUPS: { label: string; ownerOnly?: true; pages: Page[] }[] = [
  {
    label: "You",
    pages: [
      { id: "profile", label: "Profile", icon: UserRound, scope: "Your account" },
      { id: "security", label: "Security", icon: LockKeyhole, scope: "Signing in" },
      { id: "notifications", label: "Notifications", icon: Bell, scope: "Your account and devices" },
      { id: "appearance", label: "Appearance", icon: PaletteIcon, scope: "This browser" },
    ],
  },
  {
    label: "Agents",
    pages: [
      { id: "director", label: "Director", icon: Bot, scope: "All your chats" },
      { id: "models", label: "Models", icon: ListChecks, scope: "Your model picker" },
      { id: "machines", label: "Machines", icon: Monitor, scope: "Your machines" },
    ],
  },
  {
    label: "Teams",
    pages: [
      { id: "organizations", label: "Organizations", icon: Building2, scope: "Your organizations" },
      { id: "providers", label: "Providers", icon: KeyRound, scope: "A team you manage" },
      { id: "usage", label: "Usage", icon: ChartColumn, scope: "Spend and storage" },
    ],
  },
  // The server owner's alone (`serverOwner`).
  {
    label: "Server",
    ownerOnly: true,
    pages: [{ id: "accounts", label: "All accounts", icon: Users, scope: "Everyone on this server" }],
  },
];

const PAGES = GROUPS.flatMap((group) => group.pages);

/**
 * Settings, as a modal over whatever page is open: a native <dialog> shown with showModal(), so
 * focus stays inside, Esc closes it and the page behind is inert. Open while `view` isn't null.
 * Under 720px the list of pages and a page take turns (`data-view`); wider, both show.
 * `serverOwner`: the account owns this server (`AuthState::server_owner`), so it sees Accounts.
 * `passkeys`: the domain passkeys work at, if the server offers them (`AuthState::passkeys`).
 */
export function SettingsDialog({
  user,
  serverOwner,
  passkeys,
  view,
  onView,
  onClose,
}: {
  user: User;
  serverOwner: boolean;
  passkeys: string | null;
  view: SettingsView | null;
  onView: (view: SettingsView) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const nav = useRef<HTMLElement>(null);
  const back = useRef<HTMLButtonElement>(null);
  // Where the last press began: a press that starts on the backdrop and ends there closes the
  // dialog, but a text selection dragged out of a field doesn't.
  const pressedBackdrop = useRef(false);
  const shown = useRef<SettingsView | null>(null);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (view !== null && !element.open) element.showModal();
    if (view === null && element.open) element.close();
  }, [view]);

  // On a phone the list and a page take turns, so focus moves to what replaced the button pressed.
  useEffect(() => {
    const was = shown.current;
    shown.current = view;
    if (was === null || view === null || was === view) return;
    if (was === "index" && back.current?.offsetParent) back.current.focus();
    if (view === "index") nav.current?.querySelector<HTMLButtonElement>(`[data-page="${was}"]`)?.focus();
  }, [view]);

  const tab = view === "index" ? "profile" : view;
  const page = PAGES.find((item) => item.id === tab);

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
      {page !== undefined && (
        <div className="settings-frame" data-view={view === "index" ? "index" : "page"}>
          <button
            type="button"
            className="icon-btn settings-close"
            aria-label="Close"
            onClick={() => dialog.current?.close()}
          >
            <X size={ICON_SIZE.menu} aria-hidden="true" />
          </button>
          <div id="settings-title" className="settings-title">
            Settings
          </div>
          <nav ref={nav} className="settings-nav" aria-label="Settings pages">
            {GROUPS.filter((group) => !group.ownerOnly || serverOwner).map((group) => (
              <div key={group.label} role="group" aria-label={group.label}>
                <div className="settings-group" aria-hidden="true">
                  {group.label}
                </div>
                {group.pages.map((item) => {
                  const Icon = item.icon;
                  return (
                    <button
                      key={item.id}
                      type="button"
                      data-page={item.id}
                      aria-current={item.id === tab ? "page" : undefined}
                      onClick={() => onView(item.id)}
                    >
                      <Icon size={ICON_SIZE.menu} aria-hidden="true" />
                      {item.label}
                      <ChevronRight className="settings-chevron" size={ICON_SIZE.menu} aria-hidden="true" />
                    </button>
                  );
                })}
              </div>
            ))}
          </nav>
          <header className="settings-head">
            <button
              ref={back}
              type="button"
              className="icon-btn settings-back"
              aria-label="All settings"
              onClick={() => onView("index")}
            >
              <ChevronLeft size={ICON_SIZE.menu} aria-hidden="true" />
            </button>
            <div>
              <h2>{page.label}</h2>
              <p className="muted small">{page.scope}</p>
            </div>
          </header>
          {/* Keyed, so each page opens scrolled to its top. */}
          <div className="settings-panel" key={tab}>
            {tab === "profile" && <ProfileSettings user={user} serverOwner={serverOwner} />}
            {tab === "security" && <SecuritySettings passkeys={passkeys} />}
            {tab === "notifications" && <NotificationSettings />}
            {tab === "appearance" && <AppearanceSettings />}
            {tab === "director" && <DirectorSettings />}
            {tab === "models" && <ModelSettings />}
            {tab === "machines" && <MachineSettings />}
            {tab === "organizations" && <OrgSettings user={user} />}
            {tab === "providers" && <ProviderSettings />}
            {tab === "usage" && <UsageSettings />}
            {tab === "accounts" && serverOwner && <AccountsSettings user={user} />}
          </div>
        </div>
      )}
    </dialog>
  );
}
