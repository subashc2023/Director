import {
  BookOpen,
  CalendarClock,
  ChartColumn,
  ChevronRight,
  ChevronUp,
  LogOut,
  MessagesSquare,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  ScrollText,
  Settings,
  Users,
} from "lucide-react";
import { useId, useRef, useState, type ReactNode } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router";
import { api, json } from "./api";
import type { Session } from "./bindings/Session";
import type { Use } from "./bindings/Use";
import type { User } from "./bindings/User";
import { type Chat, chatGroups, chatPath, rootOf } from "./chat-groups";
import { ChatMenu } from "./chat-menu";
import { projectName } from "./labels";
import { errorText, Loaded } from "./load";
import { modelAlias } from "./model-picker";
import { openLeft, setPrefs, usePrefs } from "./prefs";
import type { SettingsView } from "./settings-dialog";
import { storageWarning } from "./storage";
import { StatusDot } from "./status-dot";
import { PromptList } from "./prompt-list";
import { WikiList } from "./wiki-list";
import { useChatList, useCatalogs } from "./shell-state";
import { ICON_SIZE } from "./icons";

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
      {leftOpen ? (
        <PanelLeftClose size={ICON_SIZE.bar} aria-hidden="true" />
      ) : (
        <PanelLeftOpen size={ICON_SIZE.bar} aria-hidden="true" />
      )}
    </button>
  );
}

/**
 * The left sidebar: a strip of square tabs, a column when collapsed and a row under the top bar
 * when expanded. Expanded, the open section's list fills the rest: the wiki's pages on the wiki,
 * the agent kinds on the Prompt tab, the chats everywhere else.
 */
export function LeftSidebar() {
  const { leftOpen } = usePrefs();
  const { pathname } = useLocation();
  const onWiki = pathname.startsWith("/wiki");
  const onPrompt = pathname.startsWith("/prompt");
  const { waiting } = useChatList();
  return (
    <>
      <nav className="strip" aria-label="Sections">
        <NavLink to="/chat" className="square" aria-label="Chat" title="Chat">
          <MessagesSquare size={ICON_SIZE.bar} aria-hidden="true" />
        </NavLink>
        <NavLink
          to="/agents"
          className="square"
          aria-label={waiting > 0 ? `Agents, ${waiting} need you` : "Agents"}
          title={waiting > 0 ? `Agents · ${waiting} need you` : "Agents"}
        >
          <Network size={ICON_SIZE.bar} aria-hidden="true" />
          {waiting > 0 && (
            <span className="count" aria-hidden="true">
              {waiting}
            </span>
          )}
        </NavLink>
        <NavLink to="/prompt" className="square" aria-label="Prompt" title="Prompt">
          <ScrollText size={ICON_SIZE.bar} aria-hidden="true" />
        </NavLink>
        <NavLink to="/wiki" className="square" aria-label="Wiki" title="Wiki">
          <BookOpen size={ICON_SIZE.bar} aria-hidden="true" />
        </NavLink>
      </nav>
      {leftOpen && <div className="panel">{onWiki ? <WikiList /> : onPrompt ? <PromptList /> : <ChatList />}</div>}
    </>
  );
}

/**
 * The chats you started, in groups (`chat-groups.ts`): starred, the Director's, a machine's with a
 * group for each project in it, the chats others shared with you, then archived. Hires aren't
 * listed: the chat they belong to is lit while one or its team page is open, and its dot sums up
 * its tree. Each group folds; the folded ones are in the prefs.
 */
function ChatList() {
  const { sessions, refreshSessions, shared } = useChatList();
  const { machines, reloadMachines } = useCatalogs();
  const { pathname } = useLocation();
  const { collapsed } = usePrefs();
  const fold = (key: string) =>
    setPrefs({ collapsed: collapsed.includes(key) ? collapsed.filter((k) => k !== key) : [...collapsed, key] });
  const group = (key: string, label: string, level: 0 | 1, body: ReactNode, path?: string) => (
    <Group key={key} label={label} title={path} level={level} folded={collapsed.includes(key)} onFold={() => fold(key)}>
      {body}
    </Group>
  );
  let shown = null;
  // The machines' names come with the chats: a group shouldn't be named for its id and then renamed.
  if (sessions.status === "ready" && machines.status !== "loading") {
    const all = sessions.data;
    const groups = chatGroups(all, machines.status === "ready" ? machines.data.machines : []);
    const openId = Number(/^\/(?:chat|team)\/(\d+)/.exec(pathname)?.[1]);
    const open = rootOf(all, openId)?.id;
    const onTeam = pathname.startsWith("/team/");
    // In a flat list (starred, archived) a manager's project is named, as nothing else says it.
    const list = (chats: Chat[], flat: boolean) => (
      <ul className="nav-list">
        {chats.map((chat) => (
          <ChatRow
            key={chat.session.id}
            chat={chat}
            all={all}
            flat={flat}
            open={chat.session.id === open}
            to={chatPath(all, chat.session.id, onTeam)}
          />
        ))}
      </ul>
    );
    const sharedChats = shared.status === "ready" ? shared.data : [];
    const sharedList = (
      <ul className="nav-list">
        {sharedChats.map((session) => (
          <SharedRow key={session.id} session={session} open={session.id === openId} />
        ))}
      </ul>
    );
    shown = all.every((s) => s.parent_id !== null) ? (
      <>
        <p className="muted">No chats yet.</p>
        {sharedChats.length > 0 && group("shared", "Shared with you", 0, sharedList)}
      </>
    ) : (
      <>
        {groups.starred.length > 0 && group("starred", "Starred", 0, list(groups.starred, true))}
        {groups.director.length > 0 && group("director", "Director", 0, list(groups.director, false))}
        {groups.machines.map((machine) =>
          group(
            machine.key,
            machine.name,
            0,
            machine.projects.map((project) =>
              group(project.key, project.label, 1, list(project.chats, false), project.path),
            ),
          ),
        )}
        {sharedChats.length > 0 && group("shared", "Shared with you", 0, sharedList)}
        {groups.archived.length > 0 && group("archived", "Archived", 0, list(groups.archived, true))}
      </>
    );
  }
  return (
    <>
      <Link to="/chat" className="button new-chat">
        <Plus size={ICON_SIZE.menu} aria-hidden="true" />
        New chat
      </Link>
      <Loaded what="chats" state={sessions} retry={refreshSessions} />
      <Loaded what="the machines" state={machines} retry={reloadMachines} />
      {shown}
    </>
  );
}

/** A group's heading, a button that folds what is under it. */
function Group({
  label,
  title,
  level,
  folded,
  onFold,
  children,
}: {
  label: string;
  /** Shown on hover: a project's full path. */
  title: string | undefined;
  level: 0 | 1;
  folded: boolean;
  onFold: () => void;
  children: ReactNode;
}) {
  const body = useId();
  return (
    <section className="nav-section" data-level={level}>
      <h3 className="nav-fold">
        <button type="button" aria-expanded={!folded} aria-controls={body} title={title} onClick={onFold}>
          <ChevronRight className="chevron" size={ICON_SIZE.inline} aria-hidden="true" />
          <span>{label}</span>
        </button>
      </h3>
      <div id={body} hidden={folded}>
        {children}
      </div>
    </section>
  );
}

/**
 * One chat you started: its dot sums up its tree, then its model; its menu is beside it. `open`:
 * it, or an agent under it, is open. `to`: its chat or its team view (`chatPath`).
 */
function ChatRow({
  chat: { session, dot },
  all,
  flat,
  open,
  to,
}: {
  chat: Chat;
  all: Session[];
  flat: boolean;
  open: boolean;
  to: string;
}) {
  const project = flat ? projectName(session) : null;
  return (
    <li className="nav-row">
      <NavLink to={to} className={({ isActive }) => (isActive || open ? "active" : "")}>
        <span className="nav-title">{session.title}</span>
        <span className="nav-meta muted">
          {project !== null && (
            <span className="nav-project" title={`Manager of ${session.folders[0] ?? project}`}>
              {project}
            </span>
          )}
          {session.schedule_id !== null && (
            <span className="nav-scheduled" title="Scheduled" role="img" aria-label="Scheduled">
              <CalendarClock size={ICON_SIZE.inline} aria-hidden="true" />
            </span>
          )}
          {session.shared && (
            <span className="nav-shared" title="Shared with its team" role="img" aria-label="Shared">
              <Users size={ICON_SIZE.inline} aria-hidden="true" />
            </span>
          )}
          {dot !== null && <StatusDot dot={dot} />}
          <span className="nav-model" title={session.model}>
            {modelAlias(session.model)}
          </span>
        </span>
      </NavLink>
      <ChatMenu chat={session} all={all} />
    </li>
  );
}

/** A chat someone shared with you: whose it is in place of its model, and no menu. */
function SharedRow({ session, open }: { session: Session; open: boolean }) {
  return (
    <li className="nav-row">
      <NavLink to={`/chat/${session.id}`} className={({ isActive }) => (isActive || open ? "active" : "")}>
        <span className="nav-title">{session.title}</span>
        <span className="nav-meta muted">
          <span className="nav-model" title={`Shared by ${session.shared_by}`}>
            {session.shared_by}
          </span>
        </span>
      </NavLink>
    </li>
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

/**
 * The bottom-left corner: your circle (and name when open), which opens the user menu. From 80%
 * of your chats' limit (`storage`, `AuthState::storage`), its Usage item says how full they are.
 */
export function UserCorner({
  user,
  storage,
  onSettings,
}: {
  user: User;
  storage: Use | null;
  onSettings: (view: SettingsView) => void;
}) {
  const { leftOpen } = usePrefs();
  const navigate = useNavigate();
  const menu = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const warning = storageWarning(storage);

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
            <ChevronUp size={ICON_SIZE.menu} aria-hidden="true" />
          </>
        )}
      </button>
      <div id={MENU_ID} popover="auto" ref={menu} className="menu" role="group" aria-label="Account menu">
        <button
          type="button"
          onClick={() => {
            menu.current?.hidePopover();
            onSettings("index");
          }}
        >
          <Settings size={ICON_SIZE.menu} aria-hidden="true" />
          Settings
        </button>
        <button
          type="button"
          onClick={() => {
            menu.current?.hidePopover();
            onSettings("usage");
          }}
        >
          <ChartColumn size={ICON_SIZE.menu} aria-hidden="true" />
          Usage
          {warning !== null && <span className="storage-warning">{warning}</span>}
        </button>
        <button type="button" onClick={() => void signOut()}>
          <LogOut size={ICON_SIZE.menu} aria-hidden="true" />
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
