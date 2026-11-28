// What the folder menu (folder-menu.tsx) lists and what choosing from it sets. No imports, so
// scripts/check-folder-picker.mjs can run it. Paths are the daemon machine's: Windows
// (`C:\dev`) or Unix (`/home/me`), told apart by their drive letter.

/** Most recent folders listed besides the chat's own. */
const MAX_RECENT = 8;

const DRIVE = /^[A-Za-z]:[\\/]/;
/** `~` and a separator: the home folder of the machine listing it, which expands it. */
const HOME = /^~[\\/]/;

/** The separator `path` uses. */
function separatorOf(path: string): string {
  return DRIVE.test(path) || path.includes("\\") ? "\\" : "/";
}

/**
 * `path` split before its last part (separators at its end ignored), the separator staying with
 * the head; `null` for a root (`C:\`, `/`), which has no last part.
 */
function lastPart(path: string): { head: string; name: string } | null {
  const trimmed = path.replace(/[\\/]+$/, "");
  const at = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  if (at < 0) return null;
  return { head: trimmed.slice(0, at + 1), name: trimmed.slice(at + 1) };
}

/** The folder's own name: `Director` for `C:\dev\Director`; a root is its own name. */
export function folderName(path: string): string {
  return lastPart(path)?.name ?? path;
}

/** The folder holding `path`: `C:\dev` for `C:\dev\Director`, `C:\` for `C:\dev`; "" for a root. */
export function folderParent(path: string): string {
  const part = lastPart(path);
  if (part === null) return "";
  const { head } = part;
  // Keep a root's separator (`C:\`, `/`); drop any other folder's.
  return DRIVE.test(head) && head.length === 3 ? head : head === "/" ? "/" : head.slice(0, -1);
}

/** What the folder button says: "No folder", the first folder's name, or "Director +2". */
export function folderLabel(folders: string[]): string {
  const [first, ...rest] = folders;
  if (first === undefined) return "No folder";
  return rest.length === 0 ? folderName(first) : `${folderName(first)} +${rest.length}`;
}

/** `path` with one separator at its end, ready for a subfolder's name to be typed after it. */
export function withSeparator(path: string): string {
  return /[\\/]$/.test(path) ? path : path + separatorOf(path);
}

/** `name` inside the folder `dir`. */
export function childPath(dir: string, name: string): string {
  return withSeparator(dir) + name;
}

/**
 * The search box's text as a path being typed: the folder to list (up to its last separator)
 * and the start of the subfolder's name after it. `null` when it is neither an absolute path nor
 * one under `~/`: then the text filters the recent folders. A share (`\\server`) isn't offered:
 * the daemon refuses it.
 */
export function splitTyped(text: string): { dir: string; prefix: string } | null {
  if (!DRIVE.test(text) && !HOME.test(text) && !(text.startsWith("/") && !text.startsWith("//"))) return null;
  const at = Math.max(text.lastIndexOf("\\"), text.lastIndexOf("/"));
  return { dir: text.slice(0, at + 1), prefix: text.slice(at + 1) };
}

/**
 * The folder the search box names, to add on Enter: separators at its end dropped, except a
 * root's. `null` when `splitTyped` finds no path. The daemon stores a `~` path expanded.
 */
export function typedFolder(text: string): string | null {
  const trimmed = text.trim();
  if (splitTyped(trimmed) === null) return null;
  const bare = trimmed.replace(/[\\/]+$/, "");
  if (bare === "") return "/";
  return /^[A-Za-z]:$/.test(bare) ? `${bare}\\` : bare;
}

/**
 * The folder Enter adds for the search box's `text`: `typedFolder`'s, except that a path under
 * `~` is built on `listedDir`, the daemon's resolved path of the folder being typed in, so it
 * matches that folder's rows. Until that folder is listed (`null`), it is added as typed.
 */
export function enteredFolder(text: string, listedDir: string | null): string | null {
  const trimmed = text.trim();
  const typed = splitTyped(trimmed);
  if (typed === null || listedDir === null || !HOME.test(trimmed)) return typedFolder(trimmed);
  return typed.prefix === "" ? listedDir : childPath(listedDir, typed.prefix);
}

/**
 * Whether the folder menu asks the daemon for a folder, given what it holds for it (`undefined`:
 * nothing yet). A failed listing isn't kept as the answer: coming back to that folder asks again.
 */
export function needsListing(held: { status: "loading" | "ready" | "error" } | undefined): boolean {
  return held === undefined || held.status === "error";
}

/** `folders` with `path` added at the end, or removed if it is there. */
export function toggleFolder(folders: string[], path: string): string[] {
  return folders.includes(path) ? folders.filter((folder) => folder !== path) : [...folders, path];
}

/**
 * The menu's Recent list: the chat's own `chosen` folders first, then the folders of `chats`
 * (most recently updated first, as the daemon lists them) that aren't among them, at most 8 of
 * those, each once.
 */
export function recentFolders(chosen: string[], chats: { folders: string[] }[]): string[] {
  const listed = new Set(chosen);
  const others: string[] = [];
  for (const chat of chats) {
    for (const folder of chat.folders) {
      if (others.length === MAX_RECENT) return [...chosen, ...others];
      if (listed.has(folder)) continue;
      listed.add(folder);
      others.push(folder);
    }
  }
  return [...chosen, ...others];
}
