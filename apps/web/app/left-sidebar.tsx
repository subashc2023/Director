import {
  BookOpen,
  ChartColumn,
  ChevronUp,
  LogOut,
  MessagesSquare,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  Settings,
} from "lucide-react";
import { useRef, useState } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router";
import { api, json } from "./api";
import type { Session } from "./bindings/Session";
import type { User } from "./bindings/User";
import { timeAgo } from "./format";
import { errorText } from "./load";
import { openLeft, setPrefs, usePrefs } from "./prefs";
import type { SettingsTab } from "./settings-dialog";
import { WikiList } from "./wiki-list";
import { useShell } from "./shell-state";

/**
 * The left sidebar's expand/collapse toggle, in the top row: at the right end of the logo's corner
 * while the sidebar is expanded, and just outside the logo's square, in the top bar, while it is
 * collapsed. app.css places it; it is one element in both places, so it keeps the focus.
 */
export function LeftToggle() {
  const { leftOpen } = usePrefs();
  return (
    <button
      type="button"
      className="square left-toggle"
      aria-label={leftOpen ? "Collapse the navigation" : "Expand the navigation"}
      title={leftOpen ? "Collapse" : "Expand"}
      aria-expanded={leftOpen}
      aria-controls="left-sidebar"
      onClick={() => (leftOpen ? setPrefs({ leftOpen: false }) : openLeft())}
    >
      {leftOpen ? <PanelLeftClose size={22} aria-hidden="true" /> : <PanelLeftOpen size={22} aria-hidden="true" />}
    </button>
  );
}

/**
 * The left sidebar: a strip of square tabs, a column when collapsed and a row under the top bar
 * when expanded. Expanded, the open section's list fills the rest: the wiki's pages on the wiki,
 * the chats everywhere else.
 */
export function LeftSidebar() {
  const { leftOpen } = usePrefs();
  const onWiki = useLocation().pathname.startsWith("/wiki");
  return (
    <>
      <nav className="strip" aria-label="Sections">
        <NavLink to="/chat" className="square" aria-label="Chat" title="Chat">
          <MessagesSquare size={22} aria-hidden="true" />
        </NavLink>
        <NavLink to="/wiki" className="square" aria-label="Wiki" title="Wiki">
          <BookOpen size={22} aria-hidden="true" />
        </NavLink>
      </nav>
      {leftOpen && <div className="panel">{onWiki ? <WikiList /> : <ChatList />}</div>}
    </>
  );
}

/**
 * The foreman's tree, depth first with each agent's agents in the order hired, then the plain
 * chats, newest first. Each with how deep it is under the foreman.
 */
function listed(sessions: Session[]): { session: Session; depth: number }[] {
  const rows: { session: Session; depth: number }[] = [];
  const add = (session: Session, depth: number) => {
    rows.push({ session, depth });
    sessions
      .filter((s) => s.parent_id === session.id)
      .sort((a, b) => a.id - b.id)
      .forEach((child) => add(child, depth + 1));
  };
  sessions.filter((s) => s.role === "foreman").forEach((foreman) => add(foreman, 0));
  sessions.filter((s) => s.role === null).forEach((plain) => rows.push({ session: plain, depth: 0 }));
  return rows;
}

function ChatList() {
  const { sessions, refreshSessions } = useShell();
  const hasForeman = sessions.status === "ready" && sessions.data.some((s) => s.role === "foreman");
  return (
    <>
      <Link to="/chat" className="button new-chat">
        <Plus size={16} aria-hidden="true" />
        New chat
      </Link>
      {sessions.status === "ready" && !hasForeman && (
        <Link to="/chat?foreman" className="muted start-foreman">
          Start your foreman
        </Link>
      )}
      {sessions.status === "loading" && <p className="muted">Loading…</p>}
      {sessions.status === "error" && (
        <div>
          <p role="alert" className="error">
            Couldn't load chats: {sessions.message}
          </p>
          <button type="button" onClick={refreshSessions}>
            Retry
          </button>
        </div>
      )}
      {sessions.status === "ready" &&
        (sessions.data.length === 0 ? (
          <p className="muted">No chats yet.</p>
        ) : (
          <ul className="nav-list">
            {listed(sessions.data).map(({ session, depth }) => (
              <li key={session.id} style={{ paddingInlineStart: `${depth * 14}px` }}>
                <NavLink to={`/chat/${session.id}`}>
                  <span className="nav-title">{session.title}</span>
                  <span className="nav-meta muted">
                    <StatusDot session={session} />
                    <time dateTime={session.updated_at}>{timeAgo(session.updated_at)}</time>
                  </span>
                </NavLink>
              </li>
            ))}
          </ul>
        ))}
    </>
  );
}

/** Working, asking for a decision, or paused; nothing when idle. */
function StatusDot({ session }: { session: Session }) {
  if (session.running) return <span className="dot" role="img" aria-label="working" />;
  if (session.awaiting_approval !== null)
    return <span className="dot asking" role="img" aria-label="needs approval" />;
  if (session.paused !== null) return <span className="dot paused" role="img" aria-label="paused" />;
  return null;
}

function initials(name: string): string {
  const letters = name
    .split(/\s+/)
    .filter((word) => word !== "")
    .slice(0, 2)
    .map((word) => Array.from(word)[0] ?? "");
  return letters.join("").toUpperCase() || "?";
}

const MENU_ID = "user-menu";

/** The bottom-left corner: your circle (and name when open), which opens the user menu. */
export function UserCorner({ user, onSettings }: { user: User; onSettings: (tab: SettingsTab) => void }) {
  const { leftOpen } = usePrefs();
  const navigate = useNavigate();
  const menu = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);

  async function signOut() {
    try {
      await api<void>("/auth/signout", json("POST", {}));
    } catch (cause) {
      setError(errorText(cause));
      return;
    }
    menu.current?.hidePopover();
    void navigate("/signin");
  }

  return (
    <>
      <button
        type="button"
        className="user-btn"
        popoverTarget={MENU_ID}
        aria-label={leftOpen ? undefined : `${user.name}: account menu`}
        title={leftOpen ? undefined : user.name}
      >
        <span className="avatar" aria-hidden="true">
          {initials(user.name)}
        </span>
        {leftOpen && (
          <>
            <span className="who">
              <span className="who-name">{user.name}</span>
              <span className="who-email muted">{user.email}</span>
            </span>
            <ChevronUp size={16} aria-hidden="true" />
          </>
        )}
      </button>
      <div id={MENU_ID} popover="auto" ref={menu} className="menu" aria-label="Account menu">
        <button
          type="button"
          onClick={() => {
            menu.current?.hidePopover();
            onSettings("account");
          }}
        >
          <Settings size={16} aria-hidden="true" />
          Settings
        </button>
        <button
          type="button"
          onClick={() => {
            menu.current?.hidePopover();
            onSettings("usage");
          }}
        >
          <ChartColumn size={16} aria-hidden="true" />
          Usage
        </button>
        <button type="button" onClick={() => void signOut()}>
          <LogOut size={16} aria-hidden="true" />
          Sign out
        </button>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </div>
    </>
  );
}
