import { Check, ChevronRight, ChevronUp, Folder, FolderOpen, FolderPlus, Monitor } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { api, json } from "./api";
import type { FolderListing } from "./bindings/FolderListing";
import type { MadeFolder } from "./bindings/MadeFolder";
import type { NewFolder } from "./bindings/NewFolder";
import {
  childPath,
  enteredFolder,
  folderLabel,
  folderName,
  folderParent,
  needsListing,
  recentFolders,
  splitTyped,
  toggleFolder,
  withSeparator,
} from "./folder-picker";
import { cuttable } from "./format";
import { errorText } from "./load";
import { LockButton } from "./machine-lock";
import { useChatList, useCatalogs, usePage, type ChatView } from "./shell-state";
import { ICON_SIZE } from "./icons";

/** One folder's subfolders, as the menu holds them. */
type Listed = { status: "loading" } | { status: "ready"; data: FolderListing } | { status: "error"; message: string };

/**
 * The bottom bar's folder button: the folders the chat's file tools work in, on this computer or
 * one of the account's machines. Its menu starts with the machine, once there is one to choose;
 * changing it leaves the chat no folders. This computer is offered only to the account it serves
 * (`MachineList.this_computer`); for anyone else, a chat on no machine has no folders to pick
 * until a machine is picked. Then it lists recent folders on that machine (the
 * chat's own, then other chats', newest first) and, once the search box holds an absolute path
 * (or one under `~/`, the machine's home folder), that folder's subfolders as the name is typed
 * (`GET /api/folders`, or `/api/machines/:id/folders`). Choosing a folder adds or removes it and
 * leaves the menu open for more; a row's › lists that folder's own subfolders. Open folder…
 * starts browsing from the folder that holds the latest recent one, else from the home folder (on
 * a machine that doesn't share it, its first shared folder). Enter adds the typed path. While a
 * folder is listed, New folder makes one in it (`POST` to the same route) and adds it.
 */
export function FolderMenu({ view }: { view: ChatView }) {
  const { sessions } = useChatList();
  const { machines, reloadMachines } = useCatalogs();
  const { setSettings } = usePage();
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const [open, setOpen] = useState(false);
  /** The space above the button and right of its left edge, in pixels: the panel is no larger. */
  const [room, setRoom] = useState({ above: 0, right: 0 });
  const [query, setQuery] = useState("");
  /** Listings fetched since the menu opened, by the folder text they were asked for. */
  const [listed, setListed] = useState<ReadonlyMap<string, Listed>>(new Map());
  const [homeError, setHomeError] = useState<string | null>(null);
  /** New folder's name, as typed, while its box is open. */
  const [naming, setNaming] = useState<string | null>(null);
  const [making, setMaking] = useState(false);
  const [makeError, setMakeError] = useState<string | null>(null);
  /** Counts closings, so a reply that arrives after one is dropped. */
  const opening = useRef(0);

  useEffect(() => {
    const element = menu.current;
    if (element === null) return;
    // It opens in the top layer, so it is placed above its button then, as the model menu is.
    const place = (event: Event) => {
      if ((event as ToggleEvent).newState !== "open" || button.current === null) return;
      const box = button.current.getBoundingClientRect();
      element.style.left = `${box.left}px`;
      element.style.bottom = `${window.innerHeight - box.top + 4}px`;
      setRoom({ above: box.top - 12, right: window.innerWidth - box.left - 8 });
    };
    const toggled = (event: Event) => {
      const opened = (event as ToggleEvent).newState === "open";
      setOpen(opened);
      // Which machines are online now.
      if (opened) reloadMachines();
      if (!opened) {
        opening.current += 1;
        setQuery("");
        setListed(new Map());
        setHomeError(null);
        setNaming(null);
        setMaking(false);
        setMakeError(null);
      }
    };
    element.addEventListener("beforetoggle", place);
    element.addEventListener("toggle", toggled);
    return () => {
      element.removeEventListener("beforetoggle", place);
      element.removeEventListener("toggle", toggled);
    };
  }, [reloadMachines]);

  useEffect(() => {
    if (open) search.current?.focus();
  }, [open]);

  const machineId = view.machineId;
  const places = machines.status === "ready" ? machines.data : null;
  const machineList = places?.machines ?? [];
  /** Whether This computer is offered; not until the list says so. */
  const thisComputer = places?.this_computer ?? false;
  /** No machine is picked and This computer isn't offered: there is nowhere to list folders. */
  const nowhere = machineId === null && !thisComputer;
  const machine = machineId === null ? null : (machineList.find((m) => m.id === machineId) ?? null);
  const machineName = machineId === null ? null : (machine?.name ?? `Machine ${machineId}`);
  /** Where folders are listed: this computer, or the chat's machine. */
  const listing = machineId === null ? "/folders" : `/machines/${machineId}/folders`;
  const typed = splitTyped(query);
  const dir = typed?.dir ?? null;
  /** Listings are kept by machine and folder: the same path on two machines is two folders. */
  const listedKey = dir === null ? null : `${machineId ?? ""}|${dir}`;
  // Each folder is fetched once while the menu is open; typing a name's start filters it here. A
  // failed one is fetched again when the typed path comes back to it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: storing a failure in `listed` must not ask again at once
  useEffect(() => {
    if (dir === null || listedKey === null || !needsListing(listed.get(listedKey))) return;
    const at = opening.current;
    const put = (entry: Listed) => {
      if (opening.current === at) setListed((current) => new Map(current).set(listedKey, entry));
    };
    put({ status: "loading" });
    api<FolderListing>(`${listing}?path=${encodeURIComponent(dir)}`).then(
      (data) => put({ status: "ready", data }),
      (cause: unknown) => put({ status: "error", message: errorText(cause) }),
    );
  }, [dir, listedKey, listing]);
  const browsed = listedKey === null ? undefined : listed.get(listedKey);
  /** The folder being browsed, once it is listed: where New folder makes one. */
  const browsedPath = browsed?.status === "ready" ? browsed.data.path : null;
  // New folder's box belongs to the folder it was opened in.
  useEffect(() => {
    setNaming(null);
    setMakeError(null);
  }, [listedKey]);

  const chosen = view.folders;
  const chats = sessions.status === "ready" ? sessions.data : [];
  const recents = recentFolders(
    chosen,
    chats.filter((chat) => chat.machine_id === machineId),
  );
  const close = () => menu.current?.hidePopover();
  const choose = (path: string) => view.setConfig({ folders: toggleFolder(chosen, path) });
  const browse = (path: string) => {
    setQuery(withSeparator(path));
    search.current?.focus();
  };

  async function openFolder() {
    setHomeError(null);
    const latest = recents[0];
    if (latest !== undefined && folderParent(latest) !== "") {
      browse(folderParent(latest));
      return;
    }
    const at = opening.current;
    try {
      const home = await api<FolderListing>(listing);
      if (opening.current !== at) return;
      const start = `${machineId ?? ""}|${withSeparator(home.path)}`;
      setListed((current) => new Map(current).set(start, { status: "ready", data: home }));
      browse(home.path);
    } catch (cause) {
      if (opening.current === at) setHomeError(errorText(cause));
    }
  }

  /** Makes the folder `name` in `parent`, lists `parent` again, and adds the new folder. */
  async function makeFolder(parent: string, name: string) {
    const at = opening.current;
    const key = listedKey;
    setMaking(true);
    setMakeError(null);
    try {
      const body: NewFolder = { parent, name };
      const made = await api<MadeFolder>(listing, json("POST", body));
      if (opening.current !== at) return;
      setNaming(null);
      setListed((current) => {
        const next = new Map(current);
        if (key !== null) next.delete(key);
        return next;
      });
      if (!chosen.includes(made.path)) choose(made.path);
    } catch (cause) {
      if (opening.current === at) setMakeError(errorText(cause));
    } finally {
      if (opening.current === at) setMaking(false);
    }
  }

  // Up and Down move through the rows and the search box, Right lists a row's subfolders, and
  // Enter in the search box adds the path typed there. Escape closes the menu (light dismiss).
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const target = event.target as HTMLElement;
    // The machine select's keys are its own: Up and Down pick a machine there.
    if (target.closest("select") !== null) return;
    const typing = target instanceof HTMLInputElement;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-row]")];
      // From a › button, from its row.
      const from = target.closest("[data-item]")?.querySelector<HTMLElement>("[data-row]") ?? target;
      const at = rows.indexOf(from);
      const next = event.key === "ArrowDown" ? (rows[at + 1] ?? rows[0]) : (rows[at - 1] ?? rows.at(-1));
      next?.focus();
      event.preventDefault();
    } else if (event.key === "ArrowRight" && !typing && target.dataset.opens !== undefined) {
      browse(target.dataset.opens);
      event.preventDefault();
    } else if (event.key === "Enter" && typing) {
      const folder = enteredFolder(query, browsedPath);
      if (folder !== null && !chosen.includes(folder)) choose(folder);
      event.preventDefault();
    }
  }

  /** A folder to choose; with `where`, the folder holding it is shown beside its name. */
  const row = (path: string, where: boolean) => {
    const name = folderName(path);
    return (
      <div key={path} className="more-row" data-item>
        <button
          type="button"
          className="menu-row"
          data-row
          data-opens={path}
          aria-pressed={chosen.includes(path)}
          title={path}
          onClick={() => choose(path)}
        >
          <Folder size={ICON_SIZE.inline} aria-hidden="true" />
          <span className="row-name">{name}</span>
          {where && <span className="muted small row-path">{folderParent(path)}</span>}
          <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="row-open"
          aria-label={`Show the folders in ${name}`}
          title="Show its folders"
          onClick={() => browse(path)}
        >
          <ChevronRight size={ICON_SIZE.menu} aria-hidden="true" />
        </button>
      </div>
    );
  };

  const noFolder = (
    <button
      type="button"
      className="menu-row"
      data-row
      aria-pressed={chosen.length === 0}
      onClick={() => {
        view.setConfig({ folders: [] });
        close();
      }}
    >
      <span className="row-name">No folder</span>
      <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
    </button>
  );

  /** The rows for the search box's text when it isn't a path: it filters the recent folders. */
  const recentRows = () => {
    const needle = query.trim().toLowerCase();
    const shown = recents.filter((path) => needle === "" || path.toLowerCase().includes(needle));
    return (
      <>
        {needle === "" && noFolder}
        <h3 className="menu-heading">Recent</h3>
        {shown.map((path) => row(path, true))}
        {shown.length === 0 && (
          <p className="menu-note muted small">
            {needle === "" ? "None yet. Type a folder's full path, or open one." : "No recent folder matches."}
          </p>
        )}
      </>
    );
  };

  /** The rows for a typed path: the subfolders of its folder whose names start as typed. */
  const pathRows = (dir: string, prefix: string) => {
    const entry: Listed = listed.get(`${machineId ?? ""}|${dir}`) ?? { status: "loading" };
    if (entry.status === "loading") return <p className="menu-note muted small">Loading…</p>;
    if (entry.status === "error") return <p className="menu-note error">{entry.message}</p>;
    const { path, folders, truncated } = entry.data;
    const start = prefix.toLowerCase();
    const shown = folders.filter((name) => name.toLowerCase().startsWith(start));
    return (
      <>
        {/* The folder itself, unless it is a root, which a chat can't hold. */}
        {prefix === "" && folderParent(path) !== "" && row(path, false)}
        <h3 className="menu-heading" title={path}>
          In {path}
        </h3>
        {shown.map((name) => row(childPath(path, name), false))}
        {shown.length === 0 && (
          <p className="menu-note muted small">
            {prefix === "" ? "No folders in it." : `No folder here starts with “${prefix}”.`}
          </p>
        )}
        {truncated && (
          <p className="menu-note muted small">It holds over 1,000 folders; only the first 1,000 are listed.</p>
        )}
      </>
    );
  };

  const cap = { maxHeight: `min(${room.above}px, 70dvh, 32rem)`, maxWidth: `min(${room.right}px, 26rem)` };
  const on = machineName === null ? "" : `${machineName}: `;
  const label = on + folderLabel(chosen);
  return (
    <>
      <button
        type="button"
        ref={button}
        className="folder-button"
        popoverTarget={`${id}-menu`}
        aria-label={`Folders: ${on}${chosen.length === 0 ? "none" : chosen.join(", ")}`}
        title={
          chosen.length === 0
            ? `Pick the folders this chat's file tools work in${machineName === null ? "" : `, on ${machineName}`}`
            : on + chosen.join("\n")
        }
      >
        <Folder size={ICON_SIZE.inline} aria-hidden="true" />
        <span
          className="folder-label"
          data-long={cuttable(label) ? "" : undefined}
          data-none={chosen.length === 0 && machineName === null ? "" : undefined}
        >
          {label}
        </span>
        <ChevronUp size={ICON_SIZE.inline} aria-hidden="true" />
      </button>
      <div
        id={`${id}-menu`}
        popover="auto"
        ref={menu}
        className="folder-menu"
        role="group"
        aria-label="Folders"
        onKeyDown={onKeyDown}
      >
        {open && (
          <div className="menu-panel folders" style={cap}>
            {(machineList.length > 0 || machineId !== null) && (
              <label className="menu-machine">
                <Monitor size={ICON_SIZE.inline} aria-hidden="true" />
                <span className="muted small">On</span>
                <select
                  data-row
                  aria-label="Machine the folders are on"
                  value={machineId ?? ""}
                  onChange={(event) =>
                    view.setConfig({ machineId: event.target.value === "" ? null : Number(event.target.value) })
                  }
                >
                  <option value="" disabled={!thisComputer}>
                    {thisComputer ? "This computer" : "Pick a machine"}
                  </option>
                  {machineId !== null && machine === null && <option value={machineId}>{machineName}</option>}
                  {machineList.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.online ? m.name : `${m.name} (offline)`}
                    </option>
                  ))}
                </select>
              </label>
            )}
            {/* A chat you start is the Director until it has a folder (sessions::top_role). */}
            {chosen.length === 0 && (view.session === null || view.session.parent_id === null) && (
              <p className="menu-note muted small">With a folder, it becomes a manager.</p>
            )}
            {machine !== null && !machine.online && (
              <p className="menu-note muted small">
                {machine.name} is offline: start <code>director-machine run</code> there.
              </p>
            )}
            {machine?.online && machine.lock.state === "locked" && (
              <>
                <p className="menu-note muted small">{machine.name} is locked: chats can't use its folders.</p>
                <LockButton machine={machine} className="menu-row" onChange={reloadMachines} />
              </>
            )}
            {nowhere ? (
              <>
                {/* Folders it kept from where it no longer may be, to clear. */}
                {chosen.length > 0 && noFolder}
                {machines.status === "loading" && <p className="menu-note muted small">Loading…</p>}
                {machines.status === "error" && (
                  <p className="menu-note error">Couldn't load your machines: {machines.message}</p>
                )}
                {machines.status === "ready" && (
                  <p className="menu-note muted small">
                    {machineList.length > 0 ? (
                      "Pick the machine its folders are on."
                    ) : (
                      <>
                        Folders are on your own computers:{" "}
                        <button
                          type="button"
                          className="link"
                          onClick={() => {
                            close();
                            setSettings("machines");
                          }}
                        >
                          add one in Settings → Machines
                        </button>
                      </>
                    )}
                  </p>
                )}
              </>
            ) : (
              <>
                <input
                  ref={search}
                  type="search"
                  className="menu-search"
                  data-row
                  aria-label="Search folders, or type a folder's full path"
                  placeholder="Search folders or type a path"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                <div className="menu-scroll">{typed === null ? recentRows() : pathRows(typed.dir, typed.prefix)}</div>
                <hr />
                {browsedPath !== null &&
                  (naming === null ? (
                    <button
                      type="button"
                      className="menu-row"
                      data-row
                      title={`Make a folder in ${browsedPath}`}
                      onClick={() => {
                        setNaming(typed?.prefix ?? "");
                        setMakeError(null);
                      }}
                    >
                      <FolderPlus size={ICON_SIZE.inline} aria-hidden="true" />
                      <span className="row-name">New folder</span>
                    </button>
                  ) : (
                    <input
                      autoFocus
                      type="text"
                      className="menu-search"
                      data-row
                      aria-label={`New folder in ${browsedPath}`}
                      placeholder="New folder's name"
                      enterKeyHint="done"
                      value={naming}
                      disabled={making}
                      onChange={(event) => setNaming(event.target.value)}
                      onKeyDown={(event) => {
                        // Its own Enter, not the search box's. Escape closes the menu, which
                        // closes this box too.
                        if (event.key !== "Enter") return;
                        event.preventDefault();
                        event.stopPropagation();
                        const name = naming.trim();
                        if (name !== "" && !making) void makeFolder(browsedPath, name);
                      }}
                    />
                  ))}
                {makeError !== null && <p className="menu-note error">{makeError}</p>}
                <button type="button" className="menu-row" data-row onClick={() => void openFolder()}>
                  <FolderOpen size={ICON_SIZE.inline} aria-hidden="true" />
                  <span className="row-name">Open folder…</span>
                </button>
                {homeError !== null && (
                  <p className="menu-note error">
                    Couldn't open {machineName === null ? "your home folder" : `a folder on ${machineName}`}:{" "}
                    {homeError}
                  </p>
                )}
              </>
            )}
            {view.configError !== null && (
              <p role="alert" className="menu-note error">
                {view.configError}
              </p>
            )}
          </div>
        )}
      </div>
    </>
  );
}
