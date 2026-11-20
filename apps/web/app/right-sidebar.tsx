import { PanelRightClose, PanelRightOpen, SlidersHorizontal, Wrench } from "lucide-react";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { useShell } from "./shell-state";
import { ConfigTab } from "./config-tab";
import { ToolsTab } from "./tools-tab";
import { ICON_SIZE } from "./icons";

const TABS: { id: RightTab; label: string; icon: typeof Wrench }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "tools", label: "Tools", icon: Wrench },
];

/**
 * The top-right corner: the active tab's name while the sidebar is open, and the expand/collapse
 * toggle at the window's right edge, which fills the corner's square while the sidebar is collapsed.
 */
export function RightCorner() {
  const { rightOpen, rightTab } = usePrefs();
  return (
    <>
      {rightOpen && <span className="corner-title">{TABS.find((tab) => tab.id === rightTab)?.label}</span>}
      <button
        type="button"
        className="square right-toggle"
        aria-label={rightOpen ? "Collapse the session panel" : "Expand the session panel"}
        title={rightOpen ? "Collapse" : "Expand"}
        aria-expanded={rightOpen}
        aria-controls="right-sidebar"
        onClick={() => (rightOpen ? setPrefs({ rightOpen: false }) : openRight(rightTab))}
      >
        {rightOpen ? <PanelRightClose size={ICON_SIZE.bar} aria-hidden="true" /> : <PanelRightOpen size={ICON_SIZE.bar} aria-hidden="true" />}
      </button>
    </>
  );
}

/**
 * The right sidebar: a strip of square tabs, then the active tab. Collapsed, the strip is a
 * column; expanded, a row under the top bar.
 */
export function RightSidebar() {
  const { rightOpen, rightTab } = usePrefs();
  return (
    <>
      <div className="strip" role="toolbar" aria-label="Session panel">
        {TABS.map((tab) => {
          const Icon = tab.icon;
          return (
            <button
              key={tab.id}
              type="button"
              className="square"
              aria-label={tab.label}
              aria-current={rightOpen && tab.id === rightTab ? "true" : undefined}
              title={tab.label}
              onClick={() => openRight(tab.id)}
            >
              <Icon size={ICON_SIZE.bar} aria-hidden="true" />
            </button>
          );
        })}
      </div>
      {rightOpen && <RightPanel tab={rightTab} />}
    </>
  );
}

function RightPanel({ tab }: { tab: RightTab }) {
  const { view } = useShell();
  if (view === null) return <p className="panel muted">No chat open.</p>;
  // Keyed by chat, so what was typed or shown for one (a budget, the next request) isn't shown for
  // the next; the open tab is a pref, and stays.
  return (
    <div
      key={view.session?.id ?? "new"}
      className="panel"
      role="region"
      aria-label={TABS.find((t) => t.id === tab)?.label}
    >
      {tab === "config" && <ConfigTab view={view} />}
      {tab === "tools" && <ToolsTab view={view} />}
    </div>
  );
}

