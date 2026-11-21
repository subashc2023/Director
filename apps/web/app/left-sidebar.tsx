import {
  Archive,
  BookOpen,
  ChartColumn,
  ChevronRight,
  ChevronUp,
  Ellipsis,
  LogOut,
  MessagesSquare,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  ScrollText,
  Settings,
  Star,
  StarOff,
  Trash,
} from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router";
import { api, json } from "./api";
import type { Session } from "./bindings/Session";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import type { Use } from "./bindings/Use";
import type { User } from "./bindings/User";
import { type Chat, chatGroups, rootOf } from "./chat-groups";
import { timeAgo } from "./format";
import { projectName } from "./labels";
import { errorText, Loaded } from "./load";
import { openLeft, setPrefs, usePrefs } from "./prefs";
import type { SettingsTab } from "./settings-dialog";
import { storageWarning } from "./storage";
import { StatusDot } from "./status-dot";
import { PromptList } from "./prompt-list";
import { WikiList } from "./wiki-list";
import { useShell } from "./shell-state";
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
      {leftOpen ? <PanelLeftClose size={ICON_SIZE.bar} aria-hidden="true" /> : <PanelLeftOpen size={ICON_SIZE.bar} aria-hidden="true" />}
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
  const { waiting } = useShell();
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

/** A chat and how deep it is under the chat nobody hired at its tree's top. */
type Row = { session: Session; depth: number };

/** `chat` and its tree: depth first, with each agent's agents in the order hired. */
export function tree(sessions: Session[], chat: Session): Row[] {
  const rows: Row[] = [];
  const add = (session: Session, depth: number) => {
    rows.push({ session, depth });
    sessions
      .filter((s) => s.parent_id === session.id)
      .sort((a, b) => a.id - b.id)
      .forEach((child) => add(child, depth + 1));
  };
  add(chat, 0);
  return rows;
}

/** What deleting `chat` asks first, naming the agents it hired, which go with it. */
export function deleteQuestion(chat: Session, all: Session[]): string {
  const hires = tree(all, chat).length - 1;
  const also = hires === 0 ? "" : hires === 1 ? " and the agent it hired" : ` and the ${hires} agents it hired`;
  return `Delete "${chat.title}"${also}? This can't be undone.`;
}

/**
 * The chats you started, in groups (`chat-groups.ts`): starred, the Director's, a machine's with a
 * group for each project in it, then archived. Hires aren't listed: the chat they belong to is
 * lit while one is open, and its dot sums up its tree. Each group folds; the folded ones are in
 * the prefs.
 */
function ChatList() {
  const { sessions, refreshSessions, machines, reloadMachines } = useShell();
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
    const open = rootOf(all, Number(/^\/chat\/(\d+)/.exec(pathname)?.[1]))?.id;
    // In a flat list (starred, archived) a manager's project is named, as nothing else says it.
    const list = (chats: Chat[], flat: boolean) => (
      <ul className="nav-list">
        {chats.map((chat) => (
          <ChatRow key={chat.session.id} chat={chat} all={all} flat={flat} open={chat.session.id === open} />
        ))}
      </ul>
    );
    shown =
      all.every((s) => s.parent_id !== null) ? (
        <p className="muted">No chats yet.</p>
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

/** One chat you started: its dot sums up its tree; its menu is beside it. `open`: it, or an agent under it, is open. */
function ChatRow({ chat: { session, dot }, all, flat, open }: { chat: Chat; all: Session[]; flat: boolean; open: boolean }) {
  const project = flat ? projectName(session) : null;
  return (
    <li className="nav-row">
      <NavLink to={`/chat/${session.id}`} className={({ isActive }) => (isActive || open ? "active" : "")}>
        <span className="nav-title">{session.title}</span>
        <span className="nav-meta muted">
          {project !== null && (
            <span className="nav-project" title={`Manager of ${session.folders[0] ?? project}`}>
              {project}
            </span>
          )}
          {dot !== null && <StatusDot dot={dot} />}
          <time dateTime={session.updated_at}>{timeAgo(session.updated_at)}</time>
        </span>
      </NavLink>
      <ChatMenu chat={session} all={all} />
    </li>
  );
}

/** Star, archive or delete a chat you started; its hires go with it. */
function ChatMenu({ chat, all }: { chat: Session; all: Session[] }) {
  const { refreshSessions } = useShell();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);

  // The menu opens in the top layer, so it is placed under its button when it opens.
  useEffect(() => {
    const element = menu.current;
    if (element === null) return;
    const place = (event: Event) => {
      if ((event as ToggleEvent).newState !== "open" || button.current === null) return;
      const box = button.current.getBoundingClientRect();
      element.style.top = `${box.bottom + 4}px`;
      element.style.left = `${box.left}px`;
    };
    element.addEventListener("beforetoggle", place);
    return () => element.removeEventListener("beforetoggle", place);
  }, []);

  async function act(change: () => Promise<unknown>) {
    setError(null);
    try {
      await change();
      menu.current?.hidePopover();
      refreshSessions();
    } catch (cause) {
      setError(errorText(cause));
    }
  }
  const mark = (fields: Pick<SessionUpdate, "starred" | "archived">) => {
    const update: SessionUpdate = { model: null, hidden_toolsets: null, tool_policies: null, provider: null, ...fields };
    return act(() => api<Session>(`/sessions/${chat.id}`, json("PATCH", update)));
  };
  const remove = () => {
    if (!window.confirm(deleteQuestion(chat, all))) return;
    void act(async () => {
      await api<void>(`/sessions/${chat.id}`, { method: "DELETE" });
      // The open chat went with it: show a new one instead.
      if (tree(all, chat).some(({ session }) => pathname === `/chat/${session.id}`)) void navigate("/chat");
    });
  };

  return (
    <>
      <button type="button" ref={button} className="nav-more" popoverTarget={id} aria-label={`${chat.title}: menu`}>
        <Ellipsis size={ICON_SIZE.menu} aria-hidden="true" />
      </button>
      <div id={id} popover="auto" ref={menu} className="menu anchored" aria-label="Chat menu">
        <button type="button" onClick={() => void mark({ starred: !chat.starred })}>
          {chat.starred ? <StarOff size={ICON_SIZE.menu} aria-hidden="true" /> : <Star size={ICON_SIZE.menu} aria-hidden="true" />}
          {chat.starred ? "Unstar" : "Star"}
        </button>
        <button type="button" onClick={() => void mark({ archived: !chat.archived })}>
          <Archive size={ICON_SIZE.menu} aria-hidden="true" />
          {chat.archived ? "Unarchive" : "Archive"}
        </button>
        <button type="button" onClick={remove}>
          <Trash size={ICON_SIZE.menu} aria-hidden="true" />
          Delete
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
  onSettings: (tab: SettingsTab) => void;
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
      <div id={MENU_ID} popover="auto" ref={menu} className="menu" aria-label="Account menu">
        <button
          type="button"
          onClick={() => {
            menu.current?.hidePopover();
            onSettings("account");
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
