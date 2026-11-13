import {
  ChartColumn,
  ChevronUp,
  FolderKanban,
  LogOut,
  MessagesSquare,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  UserRound,
} from "lucide-react";
import { useRef, useState } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router";
import { api, json } from "./api";
import type { Project } from "./bindings/Project";
import type { User } from "./bindings/User";
import { timeAgo } from "./format";
import type { Settled } from "./load";
import { errorText } from "./load";
import { isNarrow, setPrefs, usePrefs } from "./prefs";
import { useWorkspace } from "./workspace";

type LeftTab = "chat" | "usage" | "projects";

const TABS: { id: LeftTab; label: string; to: string; icon: typeof MessagesSquare }[] = [
  { id: "chat", label: "Chat", to: "/chat", icon: MessagesSquare },
  { id: "usage", label: "Usage", to: "/usage", icon: ChartColumn },
  { id: "projects", label: "Projects", to: "/projects", icon: FolderKanban },
];

function tabForPath(pathname: string): LeftTab | null {
  return TABS.find((tab) => pathname === tab.to || pathname.startsWith(`${tab.to}/`))?.id ?? null;
}

/** The tab the left sidebar shows: the route's, or on /settings and /account, the last one. */
function useShownTab(): LeftTab {
  const { pathname } = useLocation();
  const active = tabForPath(pathname);
  const [last, setLast] = useState<LeftTab>(active ?? "chat");
  if (active !== null && active !== last) setLast(active);
  return active ?? last;
}

/** The top-left corner: the expand button, or when open a collapse button and the tabs in a row. */
export function LeftHeader() {
  const { leftOpen } = usePrefs();
  const toggle = (
    <button
      type="button"
      className="icon-btn"
      aria-label={leftOpen ? "Collapse the navigation" : "Expand the navigation"}
      aria-expanded={leftOpen}
      aria-controls="left-sidebar"
      onClick={() =>
        setPrefs({ leftOpen: !leftOpen, ...(isNarrow() && !leftOpen ? { rightOpen: false } : {}) })
      }
    >
      {leftOpen ? <PanelLeftClose size={18} aria-hidden="true" /> : <PanelLeftOpen size={18} aria-hidden="true" />}
    </button>
  );
  if (!leftOpen) return toggle;
  return (
    <>
      {toggle}
      <nav className="tabs-row" aria-label="Sections">
        <TabLinks named />
      </nav>
    </>
  );
}

function TabLinks({ named }: { named: boolean }) {
  return TABS.map((tab) => {
    const Icon = tab.icon;
    return (
      <NavLink
        key={tab.id}
        to={tab.to}
        className="tab"
        title={tab.label}
        aria-label={named ? undefined : tab.label}
      >
        <Icon size={16} aria-hidden="true" />
        {named && <span>{tab.label}</span>}
      </NavLink>
    );
  });
}

/** The left sidebar's body: a column of tab icons when collapsed, else the shown tab's list. */
export function LeftBody({ projects }: { projects: Settled<Project[]> }) {
  const { leftOpen } = usePrefs();
  const tab = useShownTab();
  if (!leftOpen) {
    return (
      <nav className="tabs-col" aria-label="Sections">
        <TabLinks named={false} />
      </nav>
    );
  }
  return (
    <div className="panel">
      {tab === "chat" && <ChatList />}
      {tab === "usage" && <UsageLinks />}
      {tab === "projects" && <ProjectList projects={projects} />}
    </div>
  );
}

function ChatList() {
  const { sessions, refreshSessions } = useWorkspace();
  return (
    <>
      <Link to="/chat" className="button new-chat">
        <Plus size={16} aria-hidden="true" />
        New chat
      </Link>
      {sessions.status === "loading" && <p className="muted">Loading chats…</p>}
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
            {sessions.data.map((session) => (
              <li key={session.id}>
                <NavLink to={`/chat/${session.id}`}>
                  <span className="nav-title">{session.title}</span>
                  <span className="nav-meta muted">
                    {session.running && <span className="dot" role="img" aria-label="running" />}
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

function UsageLinks() {
  return (
    <ul className="nav-list">
      <li>
        <NavLink to="/usage" end>
          <span className="nav-title">Spend and keys</span>
        </NavLink>
      </li>
      <li>
        <NavLink to="/usage/models">
          <span className="nav-title">Models</span>
        </NavLink>
      </li>
    </ul>
  );
}

function ProjectList({ projects }: { projects: Settled<Project[]> }) {
  if (!projects.ok) {
    return (
      <p role="alert" className="error">
        Couldn't load projects: {projects.error}
      </p>
    );
  }
  return (
    <>
      <Link to="/projects" className="button new-chat">
        All projects
      </Link>
      {projects.data.length === 0 ? (
        <p className="muted">No projects yet.</p>
      ) : (
        <ul className="nav-list plain">
          {projects.data.map((project) => (
            <li key={project.id}>
              <span className="nav-title">{project.name}</span>
            </li>
          ))}
        </ul>
      )}
    </>
  );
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
export function UserCorner({ user }: { user: User }) {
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
        <Link to="/account" onClick={() => menu.current?.hidePopover()}>
          <UserRound size={16} aria-hidden="true" />
          Account
        </Link>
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
