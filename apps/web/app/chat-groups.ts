import type { Machine } from "./bindings/Machine";
import type { Session } from "./bindings/Session";
import { folderName, folderParent } from "./folder-picker.ts";
import { archivedIn, hirersOf, waitsForYou } from "./needs-you.ts";
import { type Dot, NEEDS_YOU, sessionDot } from "./status.ts";

/**
 * The left sidebar's chats (`plans/team-view.md`, Part 1): only the chats you started, in groups:
 * starred, the Director's, a group for each machine with a group for each project in it, and the
 * archived. Pure, with no React, so `node --test` runs it; `left-sidebar.tsx` draws it.
 */

/** What the folder picker calls the daemon's own disk (`Session.machine_id` null). */
export const THIS_COMPUTER = "This computer";

/** A chat you started in the list, and the dot for it and the agents under it. */
export interface Chat {
  session: Session;
  dot: Dot | null;
}

export interface Project {
  /** Stable across updates, for folding it: the machine and the folder. */
  key: string;
  /** The folder's name; with its parent's when another project on the machine has the same name. */
  label: string;
  /** The folder, in full: the label's hover. */
  path: string;
  /** Newest first. */
  chats: Chat[];
}

export interface MachineGroup {
  key: string;
  name: string;
  /** By label. */
  projects: Project[];
}

export interface ChatGroups {
  /** Starred and not archived, newest first. */
  starred: Chat[];
  /** The chats with no folders, so on no machine, newest first. */
  director: Chat[];
  /** By name. */
  machines: MachineGroup[];
  /** Newest first. */
  archived: Chat[];
}

const byName = (a: string, b: string) => a.localeCompare(b, "en");
/** Newest `updated_at` first (one fixed-width UTC format), the later-made chat first when equal. */
const newestFirst = (a: Chat, b: Chat) =>
  a.session.updated_at < b.session.updated_at
    ? 1
    : a.session.updated_at > b.session.updated_at
      ? -1
      : b.session.id - a.session.id;

/** `session` and the agents under it, however deep. */
function treeOf(root: Session, children: ReadonlyMap<number, Session[]>): Session[] {
  const members: Session[] = [];
  const visit = (session: Session) => {
    members.push(session);
    for (const child of children.get(session.id) ?? []) visit(child);
  };
  visit(root);
  return members;
}

/**
 * What a chat's dot shows for its whole tree, since its agents aren't listed: what needs you (an
 * ask you hold, or an agent paused for you), then a turn running, then an ask an agent holds, then
 * a pause, then a wait. Null when nothing in it is doing any of those.
 */
function treeDot(
  members: readonly Session[],
  hirers: ReadonlySet<number>,
  titles: ReadonlyMap<number, string>,
): Dot | null {
  let best: { rank: number; dot: Dot } | null = null;
  for (const member of members) {
    const shown = sessionDot(member, titles);
    const needs = waitsForYou(member, hirers);
    if (shown === null && !needs) continue;
    // `shown` words a member's own state, in the order working, ask, paused, waiting.
    const rank = needs
      ? 0
      : member.running
        ? 1
        : member.awaiting_approval !== null
          ? 2
          : member.paused !== null
            ? 3
            : 4;
    const dot = needs ? NEEDS_YOU : shown;
    if (dot !== null && (best === null || rank < best.rank)) best = { rank, dot };
  }
  return best?.dot ?? null;
}

/** The chat `id` belongs to: itself, or the chat you started that hired the agent, through its hirers. */
export function rootOf(sessions: readonly Session[], id: number): Session | undefined {
  let at = sessions.find((session) => session.id === id);
  while (at !== undefined && at.parent_id !== null) {
    const parent: number = at.parent_id;
    at = sessions.find((session) => session.id === parent);
  }
  return at;
}

/** The chat you started that `id` belongs to, when its tree has at least one hire: the chats with a team view. */
export function teamRootOf(sessions: readonly Session[], id: number): Session | undefined {
  const root = rootOf(sessions, id);
  return root !== undefined && sessions.some((session) => session.parent_id === root.id) ? root : undefined;
}

/**
 * Where the chat list opens chat `id`: from the team view (`onTeam`), its team view while its tree
 * has a hire, so moving between chats keeps the view; else its chat.
 */
export function chatPath(sessions: readonly Session[], id: number, onTeam: boolean): string {
  return onTeam && teamRootOf(sessions, id) !== undefined ? `/team/${id}` : `/chat/${id}`;
}

/** The account's sessions as the sidebar groups them; `machines` names `Session.machine_id`. */
export function chatGroups(
  sessions: readonly Session[],
  machines: readonly Pick<Machine, "id" | "name">[],
): ChatGroups {
  const children = new Map<number, Session[]>();
  for (const session of sessions) {
    if (session.parent_id !== null)
      children.set(session.parent_id, [...(children.get(session.parent_id) ?? []), session]);
  }
  const hirers = hirersOf(sessions);
  const archived = archivedIn(sessions);
  const titles = new Map(sessions.map((session) => [session.id, session.title]));
  // An archived agent was stopped: it adds nothing to its chat's dot.
  const chats = sessions
    .filter((session) => session.parent_id === null)
    .map(
      (session): Chat => ({
        session,
        dot: treeDot(
          treeOf(session, children).filter((member) => !archived.has(member.id)),
          hirers,
          titles,
        ),
      }),
    )
    .sort(newestFirst);

  const groups: ChatGroups = { starred: [], director: [], machines: [], archived: [] };
  const placed = new Map<string, { name: string; projects: Map<string, Chat[]> }>();
  for (const chat of chats) {
    const { session } = chat;
    const path = session.folders[0];
    if (session.archived) groups.archived.push(chat);
    else if (session.starred) groups.starred.push(chat);
    else if (path === undefined) groups.director.push(chat);
    else {
      const key = `machine:${session.machine_id ?? "this"}`;
      const name =
        session.machine_id === null
          ? THIS_COMPUTER
          : (machines.find((m) => m.id === session.machine_id)?.name ?? `Machine ${session.machine_id}`);
      const machine = placed.get(key) ?? { name, projects: new Map<string, Chat[]>() };
      machine.projects.set(path, [...(machine.projects.get(path) ?? []), chat]);
      placed.set(key, machine);
    }
  }
  groups.machines = [...placed]
    .map(([key, { name, projects }]) => ({ key, name, projects: projectsOf(key, projects) }))
    .sort((a, b) => byName(a.name, b.name));
  return groups;
}

/** A machine's projects by label: the folder's name, and its parent's when two share the name. */
function projectsOf(machineKey: string, byPath: ReadonlyMap<string, Chat[]>): Project[] {
  const counts = new Map<string, number>();
  for (const path of byPath.keys()) counts.set(folderName(path), (counts.get(folderName(path)) ?? 0) + 1);
  return [...byPath]
    .map(([path, chats]): Project => {
      const name = folderName(path);
      const parent = folderName(folderParent(path));
      const label = (counts.get(name) ?? 0) > 1 && parent !== "" ? `${parent}/${name}` : name;
      return { key: `project:${machineKey}:${path}`, label, path, chats };
    })
    .sort((a, b) => byName(a.label, b.label) || byName(a.path, b.path));
}
