import { Archive, Ellipsis, Pencil, Star, StarOff, Trash, Users } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { useLocation, useNavigate } from "react-router";
import { api, json } from "./api";
import type { Session } from "./bindings/Session";
import type { SessionUpdate } from "./bindings/SessionUpdate";
import { confirmDialog, textDialog } from "./dialogs";
import { ICON_SIZE } from "./icons";
import { errorText } from "./load";
import { useCatalogs, useChatList } from "./shell-state";

/** How long a title can be: `TITLE_MAX_CHARS` in sessions.rs. */
const TITLE_MAX = 80;

/** A chat and how deep it is under the chat nobody hired at its tree's top. */
type Row = { session: Session; depth: number };

/** `chat` and its tree: depth first, with each agent's agents in the order hired. */
export function tree(sessions: Session[], chat: Session): Row[] {
  const rows: Row[] = [];
  const add = (session: Session, depth: number) => {
    rows.push({ session, depth });
    const children = sessions.filter((s) => s.parent_id === session.id).sort((a, b) => a.id - b.id);
    for (const child of children) add(child, depth + 1);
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

/** What sharing `chat` with `team` asks first: what its members will see. */
export function shareQuestion(chat: Session, team: string): string {
  return `Share "${chat.title}" with ${team}? They'll see it as it runs: every message and tool result, not your notes.`;
}

/**
 * The menu of a chat or an agent, in the chat list and on the Agents page and team view's cards:
 * Archive or Unarchive for any, which stops it and what is below it; Star, Rename, Share and
 * Delete only for a chat you started, whose hires go with it. Share is for a chat in a team other
 * than your personal one (`plans/chat-sharing.md`). Rename asks for the title; Share and Delete
 * ask first.
 */
export function ChatMenu({ chat, all }: { chat: Session; all: Session[] }) {
  const { refreshSessions } = useChatList();
  const { teams } = useCatalogs();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const yours = chat.parent_id === null;
  const team = teams.status === "ready" ? teams.data.find((team) => team.id === chat.team_id) : undefined;
  const sharable = yours && team !== undefined && !team.personal;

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
      // Rename and Delete close the menu to ask first; it opens again to show what went wrong.
      if (menu.current?.matches(":popover-open") === false) menu.current.showPopover();
    }
  }
  const mark = (fields: Pick<SessionUpdate, "starred" | "archived" | "title" | "shared">) => {
    const update: SessionUpdate = {
      model: null,
      hidden_toolsets: null,
      tool_policies: null,
      provider: null,
      ...fields,
    };
    return act(() => api<Session>(`/sessions/${chat.id}`, json("PATCH", update)));
  };
  // Each closes the menu first, which puts focus back on its button, where the dialog returns it.
  const rename = async () => {
    menu.current?.hidePopover();
    const question = { title: "Rename chat", value: chat.title, action: "Rename", maxLength: TITLE_MAX };
    const title = await textDialog(question);
    // Cancelled, or left as it was.
    if (title === null || title.trim() === chat.title) return;
    await mark({ title });
  };
  const share = async () => {
    if (chat.shared) return mark({ shared: false });
    menu.current?.hidePopover();
    if (!(await confirmDialog({ message: shareQuestion(chat, team?.name ?? "its team"), action: "Share" }))) return;
    await mark({ shared: true });
  };
  const remove = async () => {
    menu.current?.hidePopover();
    if (!(await confirmDialog({ message: deleteQuestion(chat, all), action: "Delete", danger: true }))) return;
    await act(async () => {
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
      <div id={id} popover="auto" ref={menu} className="menu anchored" role="group" aria-label="Chat menu">
        {yours && (
          <button type="button" onClick={() => void mark({ starred: !chat.starred })}>
            {chat.starred ? (
              <StarOff size={ICON_SIZE.menu} aria-hidden="true" />
            ) : (
              <Star size={ICON_SIZE.menu} aria-hidden="true" />
            )}
            {chat.starred ? "Unstar" : "Star"}
          </button>
        )}
        {yours && (
          <button type="button" onClick={() => void rename()}>
            <Pencil size={ICON_SIZE.menu} aria-hidden="true" />
            Rename
          </button>
        )}
        {sharable && (
          <button type="button" onClick={() => void share()}>
            <Users size={ICON_SIZE.menu} aria-hidden="true" />
            {chat.shared ? "Stop sharing" : `Share with ${team.name}`}
          </button>
        )}
        <button type="button" onClick={() => void mark({ archived: !chat.archived })}>
          <Archive size={ICON_SIZE.menu} aria-hidden="true" />
          {chat.archived ? "Unarchive" : "Archive"}
        </button>
        {yours && (
          <button type="button" onClick={() => void remove()}>
            <Trash size={ICON_SIZE.menu} aria-hidden="true" />
            Delete
          </button>
        )}
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
      </div>
    </>
  );
}
