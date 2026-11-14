import { Check, ChevronRight, ChevronUp, Folder, FolderOpen } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { api } from "./api";
import type { FolderListing } from "./bindings/FolderListing";
import {
  childPath,
  folderLabel,
  folderName,
  folderParent,
  recentFolders,
  splitTyped,
  toggleFolder,
  typedFolder,
  withSeparator,
} from "./folder-picker";
import { errorText } from "./load";
import { useShell, type ChatView } from "./shell-state";

/** One folder's subfolders, as the menu holds them. */
type Listed = { status: "loading" } | { status: "ready"; data: FolderListing } | { status: "error"; message: string };

/**
 * The bottom bar's folder button: the folders on the daemon's machine that the chat's file tools
 * work in. Its menu lists recent folders (the chat's own, then other chats', newest first) and,
 * once the search box holds an absolute path, that folder's subfolders as the name is typed, from
 * the daemon (`GET /api/folders`). Choosing a folder adds or removes it and leaves the menu open
 * for more; a row's › lists that folder's own subfolders. Open folder… starts browsing from the
 * folder that holds the latest recent one, else from the home folder. Enter adds the typed path.
 */
export function FolderMenu({ view }: { view: ChatView }) {
  const { sessions } = useShell();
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
      if (!opened) {
        opening.current += 1;
        setQuery("");
        setListed(new Map());
        setHomeError(null);
      }
    };
    element.addEventListener("beforetoggle", place);
    element.addEventListener("toggle", toggled);
    return () => {
      element.removeEventListener("beforetoggle", place);
      element.removeEventListener("toggle", toggled);
    };
  }, []);

  useEffect(() => {
    if (open) search.current?.focus();
  }, [open]);

  const typed = splitTyped(query);
  const dir = typed?.dir ?? null;
  // Each folder is fetched once while the menu is open; typing a name's start filters it here.
  useEffect(() => {
    if (dir === null || listed.has(dir)) return;
    const at = opening.current;
    const put = (entry: Listed) => {
      if (opening.current === at) setListed((current) => new Map(current).set(dir, entry));
    };
    put({ status: "loading" });
    api<FolderListing>(`/folders?path=${encodeURIComponent(dir)}`).then(
      (data) => put({ status: "ready", data }),
      (cause: unknown) => put({ status: "error", message: errorText(cause) }),
    );
  }, [dir, listed]);

  const chosen = view.folders;
  const recents = recentFolders(chosen, sessions.status === "ready" ? sessions.data : []);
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
      const home = await api<FolderListing>("/folders");
      if (opening.current !== at) return;
      const start = withSeparator(home.path);
      setListed((current) => new Map(current).set(start, { status: "ready", data: home }));
      browse(home.path);
    } catch (cause) {
      if (opening.current === at) setHomeError(errorText(cause));
    }
  }

  // Up and Down move through the rows and the search box, Right lists a row's subfolders, and
  // Enter in the search box adds the path typed there. Escape closes the menu (light dismiss).
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const target = event.target as HTMLElement;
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
      const folder = typedFolder(query);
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
          <Folder size={14} aria-hidden="true" />
          <span className="row-name">{name}</span>
          {where && <span className="muted small row-path">{folderParent(path)}</span>}
          <Check className="tick" size={16} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="row-open"
          aria-label={`Show the folders in ${name}`}
          title="Show its folders"
          onClick={() => browse(path)}
        >
          <ChevronRight size={16} aria-hidden="true" />
        </button>
      </div>
    );
  };

  /** The rows for the search box's text when it isn't a path: it filters the recent folders. */
  const recentRows = () => {
    const needle = query.trim().toLowerCase();
    const shown = recents.filter((path) => needle === "" || path.toLowerCase().includes(needle));
    return (
      <>
        {needle === "" && (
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
            <Check className="tick" size={16} aria-hidden="true" />
          </button>
        )}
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
    const listing: Listed = listed.get(dir) ?? { status: "loading" };
    if (listing.status === "loading") return <p className="menu-note muted small">Loading…</p>;
    if (listing.status === "error") return <p className="menu-note error">{listing.message}</p>;
    const { path, folders, truncated } = listing.data;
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
  return (
    <>
      <button
        type="button"
        ref={button}
        className="folder-button"
        popoverTarget={`${id}-menu`}
        aria-label={`Folders: ${chosen.length === 0 ? "none" : chosen.join(", ")}`}
        title={chosen.length === 0 ? "Pick the folders this chat's file tools work in" : chosen.join("\n")}
      >
        <Folder size={14} aria-hidden="true" />
        <span className="folder-label">{folderLabel(chosen)}</span>
        <ChevronUp size={14} aria-hidden="true" />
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
            <button type="button" className="menu-row" data-row onClick={() => void openFolder()}>
              <FolderOpen size={14} aria-hidden="true" />
              <span className="row-name">Open folder…</span>
            </button>
            {homeError !== null && <p className="menu-note error">Couldn't open your home folder: {homeError}</p>}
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
