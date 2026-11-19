// Tests for what the folder menu lists and what choosing from it sets (app/folder-picker.ts).
import assert from "node:assert/strict";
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
  typedFolder,
  withSeparator,
} from "../app/folder-picker.ts";

const tests = {
  "a folder's name and the folder holding it, on Windows and Unix"() {
    const cases = [
      ["C:\\dev\\Director", "Director", "C:\\dev"],
      ["C:\\dev", "dev", "C:\\"],
      ["C:\\dev\\", "dev", "C:\\"],
      ["/home/me/site", "site", "/home/me"],
      ["/home", "home", "/"],
    ];
    for (const [path, name, parent] of cases) {
      assert.equal(folderName(path), name, path);
      assert.equal(folderParent(path), parent, path);
    }
  },

  "a root is its own name and has no parent"() {
    for (const root of ["C:\\", "/"]) {
      assert.equal(folderName(root), root);
      assert.equal(folderParent(root), "");
    }
  },

  "the button names no folder, one, or the first and how many more"() {
    assert.equal(folderLabel([]), "No folder");
    assert.equal(folderLabel(["C:\\dev\\Director"]), "Director");
    assert.equal(folderLabel(["C:\\dev\\Director", "C:\\dev\\Daz", "D:\\art"]), "Director +2");
  },

  "a subfolder's path joins with the folder's own separator"() {
    assert.equal(childPath("C:\\dev", "Director"), "C:\\dev\\Director");
    assert.equal(childPath("C:\\", "dev"), "C:\\dev");
    assert.equal(childPath("/home/me", "site"), "/home/me/site");
    assert.equal(childPath("/", "home"), "/home");
    assert.equal(withSeparator("C:\\dev\\"), "C:\\dev\\");
  },

  "typed text is a path only when absolute; the part after the last separator is a name's start"() {
    assert.deepEqual(splitTyped("C:\\dev\\Di"), { dir: "C:\\dev\\", prefix: "Di" });
    assert.deepEqual(splitTyped("C:\\"), { dir: "C:\\", prefix: "" });
    assert.deepEqual(splitTyped("c:/dev/"), { dir: "c:/dev/", prefix: "" });
    assert.deepEqual(splitTyped("/home/me"), { dir: "/home/", prefix: "me" });
    // `~` and a separator start a path under the machine's home folder, which the daemon expands.
    assert.deepEqual(splitTyped("~/"), { dir: "~/", prefix: "" });
    assert.deepEqual(splitTyped("~/dev/Di"), { dir: "~/dev/", prefix: "Di" });
    assert.deepEqual(splitTyped("~\\Documents"), { dir: "~\\", prefix: "Documents" });
    for (const text of ["", "Director", "dev\\Director", "C:", "C:dev", "\\\\server\\share", "//server/share", "~", "~me/x"]) {
      assert.equal(splitTyped(text), null, text);
    }
  },

  "Enter adds the typed folder without its end separator, but a root keeps its own"() {
    assert.equal(typedFolder(" C:\\dev\\Director\\ "), "C:\\dev\\Director");
    assert.equal(typedFolder("/home/me/"), "/home/me");
    assert.equal(typedFolder("C:\\"), "C:\\");
    assert.equal(typedFolder("/"), "/");
    assert.equal(typedFolder("~/dev/"), "~/dev");
    assert.equal(typedFolder("~/"), "~");
    assert.equal(typedFolder("Director"), null);
  },

  "Enter builds a ~ path on the folder the daemon listed for it, so it matches the rows"() {
    assert.equal(enteredFolder("~/Documents", "C:\\Users\\me"), "C:\\Users\\me\\Documents");
    assert.equal(enteredFolder(" ~/ ", "C:\\Users\\me"), "C:\\Users\\me");
    assert.equal(enteredFolder("~/Documents/", "C:\\Users\\me\\Documents"), "C:\\Users\\me\\Documents");
    assert.equal(enteredFolder("~/site", "/home/me"), "/home/me/site");
    // Not listed yet: added as typed, and the daemon expands it when it stores the folder.
    assert.equal(enteredFolder("~/Documents", null), "~/Documents");
    // Other paths stay as typed.
    assert.equal(enteredFolder("C:\\dev\\Director\\", "C:\\dev\\Director"), "C:\\dev\\Director");
    assert.equal(enteredFolder("Director", null), null);
  },

  "choosing a folder adds it at the end, or takes it out"() {
    assert.deepEqual(toggleFolder(["/a"], "/b"), ["/a", "/b"]);
    assert.deepEqual(toggleFolder(["/a", "/b"], "/a"), ["/b"]);
  },

  "a folder is listed when nothing is held for it, and again after a failed listing"() {
    assert.equal(needsListing(undefined), true);
    assert.equal(needsListing({ status: "error" }), true);
    assert.equal(needsListing({ status: "loading" }), false);
    assert.equal(needsListing({ status: "ready" }), false);
  },

  "recent folders: the chat's own first, then other chats' newest first, each once, at most 8 more"() {
    const chats = [{ folders: ["/b", "/a"] }, { folders: [] }, { folders: ["/c", "/b"] }];
    assert.deepEqual(recentFolders(["/a"], chats), ["/a", "/b", "/c"]);
    const many = [{ folders: Array.from({ length: 12 }, (_, i) => `/f${i}`) }];
    const listed = recentFolders(["/mine", "/also"], many);
    assert.deepEqual(listed.slice(0, 2), ["/mine", "/also"]);
    assert.equal(listed.length, 10);
    assert.equal(listed.at(-1), "/f7");
  },
};

let failed = 0;
for (const [name, run] of Object.entries(tests)) {
  try {
    run();
  } catch (err) {
    failed += 1;
    console.error(`folder picker: FAILED: ${name}\n${err.message}`);
  }
}
if (failed > 0) process.exit(1);
console.log(`folder picker: OK (${Object.keys(tests).length} checks)`);
