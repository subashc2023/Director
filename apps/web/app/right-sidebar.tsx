import {
  Brain,
  BrainOff,
  ListChecks,
  PanelRightClose,
  PanelRightOpen,
  Plane,
  SlidersHorizontal,
  Wrench,
  WrenchOff,
} from "lucide-react";
import { useId } from "react";
import { useLocation } from "react-router";
import { openRight, setPrefs, usePrefs, type RightTab } from "./prefs";
import { useOpenChat, type ChatView } from "./shell-state";
import { ConfigTab } from "./config-tab";
import { Switch } from "./switch";
import { TasksTab } from "./tasks-tab";
import { allShown, setAllToolsets, ToolsTab, useToolsets } from "./tools-tab";
import { ICON_SIZE } from "./icons";

const TABS: { id: RightTab; label: string; icon: typeof Wrench }[] = [
  { id: "config", label: "Config", icon: SlidersHorizontal },
  { id: "tools", label: "Tools", icon: Wrench },
  { id: "tasks", label: "Tasks", icon: ListChecks },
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
        {rightOpen ? (
          <PanelRightClose size={ICON_SIZE.bar} aria-hidden="true" />
        ) : (
          <PanelRightOpen size={ICON_SIZE.bar} aria-hidden="true" />
        )}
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

/**
 * The open chat's view; none on the Agents page, whose schedule editor sets a draft for its pickers
 * alone, nor on the team view, which shows its tasks itself, nor for a chat someone shared with
 * you, whose settings are theirs. Without one, the shell leaves out the right bar.
 */
export function useChatView(): ChatView | null {
  const { view } = useOpenChat();
  const { pathname } = useLocation();
  if (view?.session?.shared_by != null) return null;
  return pathname.startsWith("/agents") || pathname.startsWith("/team/") ? null : view;
}

function RightPanel({ tab }: { tab: RightTab }) {
  const view = useChatView();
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
      {tab === "tasks" && <TasksTab view={view} />}
    </div>
  );
}

/**
 * The bottom-right corner: what the open chat can reach, its memory and its tools, and who answers
 * its asks (Autopilot), as three switches; nothing without a chat. Collapsed, the corner is one
 * square whose glyphs show all three, and which opens the switches above it, as the account corner
 * opens its menu on the left.
 */
export function RightBottomCorner() {
  const view = useChatView();
  const { rightOpen } = usePrefs();
  if (view === null) return null;
  return rightOpen ? <ReachSwitches view={view} /> : <ReachButton view={view} />;
}

/**
 * Memory: a draft's to set; a chat keeps the one it started with. Tools: show or hide them all.
 * Autopilot: a draft's or a chat's to set; a hire has its chat's.
 */
function ReachSwitches({ view }: { view: ChatView }) {
  const toolsets = useToolsets(view);
  const ready = toolsets.status === "ready" ? toolsets.data : null;
  const setMemory = view.setMemory;
  const setAutopilot = view.setAutopilot;
  return (
    <div className="reach">
      <Switch
        checked={view.memory}
        disabled={setMemory === null}
        onChange={(on) => setMemory?.(on)}
        title={setMemory === null ? "Set when it starts" : "Past chats, the wiki and notes"}
      >
        Memory
      </Switch>
      <Switch
        checked={ready !== null && allShown(view, ready)}
        disabled={ready === null}
        onChange={(on) => ready !== null && setAllToolsets(view, ready, on)}
        title={view.sharedTools ? "For every chat with the Director" : undefined}
      >
        Tools
      </Switch>
      <Switch
        checked={view.autopilot}
        disabled={setAutopilot === null}
        onChange={(on) => setAutopilot?.(on)}
        title={setAutopilot === null ? "Set in its chat" : "The sentinel answers asks"}
      >
        Autopilot
      </Switch>
    </div>
  );
}

function ReachButton({ view }: { view: ChatView }) {
  const id = useId();
  const toolsets = useToolsets(view);
  const tools = toolsets.status === "ready" && allShown(view, toolsets.data);
  const label = `Memory ${view.memory ? "on" : "off"}, tools ${tools ? "on" : "off"}, autopilot ${view.autopilot ? "on" : "off"}`;
  const MemoryGlyph = view.memory ? Brain : BrainOff;
  const ToolsGlyph = tools ? Wrench : WrenchOff;
  return (
    <>
      <button type="button" className="square reach-button" popoverTarget={id} aria-label={label} title={label}>
        {/* Three menu-size glyphs would fill the square to its edges, so these are the inline size. */}
        <MemoryGlyph size={ICON_SIZE.inline} aria-hidden="true" data-off={view.memory ? undefined : ""} />
        <ToolsGlyph size={ICON_SIZE.inline} aria-hidden="true" data-off={tools ? undefined : ""} />
        {/* No crossed-out plane in the icon set: off, it is only dimmed. */}
        <Plane size={ICON_SIZE.inline} aria-hidden="true" data-off={view.autopilot ? undefined : ""} />
      </button>
      <div id={id} popover="auto" className="menu reach-menu" role="group" aria-label="Memory, tools and autopilot">
        <ReachSwitches view={view} />
      </div>
    </>
  );
}
