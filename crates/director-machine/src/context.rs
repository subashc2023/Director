//! What a chat's system prompt is built from on a machine's disk: the project's instruction files
//! (`AGENTS.md`, else `CLAUDE.md`, in each chat folder and its parents) and the skills in the chat
//! folders (`.agents/skills/*/SKILL.md`, `.claude/skills/*/SKILL.md`). `Op::LoadContext` reads
//! both in one round trip. Nothing here is read outside the machine's shared roots, inside its
//! data directory or from a name the file tools protect, even by a link; what can't be used is
//! reported in `skipped`, never silently dropped.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::folders::{self, Roots};
use crate::fs_scope;

/// Longest instruction file kept, in characters; the rest is cut, with a marker.
pub const MAX_FILE_CHARS: usize = 32_000;
/// Longest all instruction files together are kept, in characters (their markers not counted).
pub const MAX_TOTAL_CHARS: usize = 64_000;
/// Longest skill description kept, in characters; the rest is cut.
pub const MAX_DESCRIPTION_CHARS: usize = 1_024;

/// Instruction file names, in the order tried in each directory: only the first found is read.
const INSTRUCTION_NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// Where a chat folder keeps skills, each a directory holding a `SKILL.md`. Joined a name at a
/// time, so the paths reported use the OS's own separator throughout.
const SKILL_DIRS: [[&str; 2]; 2] = [[".agents", "skills"], [".claude", "skills"]];
/// A skill's frontmatter is read from this many bytes of its file; a longer one counts as unclosed.
const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;
/// Where a chat folder keeps agent types, each a `<name>.md`, as Claude Code keeps its agents.
const TYPE_DIRS: [[&str; 2]; 2] = [[".agents", "agents"], [".claude", "agents"]];
/// Longest agent type file sent, in bytes: past it, one is left out (a body over 32,000
/// characters is refused anyway).
pub const MAX_TYPE_BYTES: usize = 128 * 1024;
/// Most agent type files sent for a chat.
pub const MAX_TYPES: usize = 50;
/// The byte order mark some editors put at the start of a UTF-8 file.
const BOM: u32 = 0xFEFF;

#[derive(Debug, Serialize, Deserialize)]
pub struct LoadedContext {
    /// Instruction files, outermost directory first, deduplicated by path.
    pub instructions: Vec<LoadedFile>,
    /// Skills found in the chat folders, ordered by folder then by name.
    pub skills: Vec<SkillRef>,
    /// Agent type files in the chat folders, whole and unread (the daemon reads them), ordered by
    /// folder then by path.
    #[serde(default)]
    pub agent_types: Vec<LoadedFile>,
    /// What was found but couldn't be used, each "<path>: <why>" (unreadable, not UTF-8, a skill
    /// without a name or description, ...). Shown to the user, not the model.
    pub skipped: Vec<String>,
    /// The chat's scratch folder, when the server named one and it could be made
    /// (`protocol::Op::LoadContext`); `None` from an older machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LoadedFile {
    pub path: String,
    pub text: String,
    /// The text was cut at the per-file or total cap.
    pub cut: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SkillRef {
    pub name: String,
    pub description: String,
    /// The SKILL.md file.
    pub path: String,
}

/// The instruction files and skills for a chat holding `folders` (stored resolved), or why not
/// (a message for the client): a folder `roots` doesn't serve. Reads the filesystem.
pub(crate) fn load(
    folders: &[String],
    data_dir: &Path,
    roots: &Roots,
) -> Result<LoadedContext, String> {
    // Folders are stored resolved: one with `..`, or that leads outside what's shared, isn't
    // one, and the files around it go unnamed. One that is gone is left to the loaders.
    let shared = |folder: &str| {
        let path = Path::new(folder);
        !path.components().any(|part| part == Component::ParentDir)
            && roots.allows(&dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    };
    if let Some(folder) = folders.iter().find(|folder| !shared(folder)) {
        return Err(folders::not_shared(folder));
    }
    let mut skipped = Vec::new();
    let instructions = load_instructions(folders, data_dir, roots, &mut skipped);
    let skills = load_skills(folders, data_dir, roots, &mut skipped);
    let agent_types = load_types(folders, data_dir, roots, &mut skipped);
    Ok(LoadedContext {
        instructions,
        skills,
        agent_types,
        skipped,
        scratch: None,
    })
}

/// The agent type files (`TYPE_DIRS`) in the chat folders, whole, ordered by folder then by path:
/// at most `MAX_TYPES`, each at most `MAX_TYPE_BYTES`, read as instruction files are. What can't
/// be sent goes to `skipped`.
fn load_types(
    folders: &[String],
    data_dir: &Path,
    roots: &Roots,
    skipped: &mut Vec<String>,
) -> Vec<LoadedFile> {
    let mut files = Vec::new();
    for folder in folders {
        let mut found = Vec::new();
        for [parent, kinds] in TYPE_DIRS {
            let dir = Path::new(folder).join(parent).join(kinds);
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    skipped.push(format!("{}: {err}", dir.display()));
                    continue;
                }
            };
            for entry in entries {
                match entry {
                    Ok(entry) => {
                        let path = entry.path();
                        if path.extension().is_some_and(|ext| ext == "md") && path.is_file() {
                            found.push(path);
                        }
                    }
                    Err(err) => skipped.push(format!("{}: {err}", dir.display())),
                }
            }
        }
        found.sort();
        for path in found {
            let shown = path.display().to_string();
            if files.len() == MAX_TYPES {
                skipped.push(format!("{shown}: more than {MAX_TYPES} agent types"));
                continue;
            }
            match in_scope(&path, data_dir, roots).and_then(|()| read_text(&path, MAX_TYPE_BYTES)) {
                Ok((_, true)) => {
                    skipped.push(format!("{shown}: longer than {} KB", MAX_TYPE_BYTES / 1024))
                }
                Ok((text, false)) => files.push(LoadedFile {
                    path: shown,
                    text,
                    cut: false,
                }),
                Err(why) => skipped.push(format!("{shown}: {why}")),
            }
        }
    }
    files
}

/// Each chat folder's chain of directories up to the edge of what's shared, outermost first
/// within a folder, folders in the order given, each directory once.
fn instruction_dirs(folders: &[String], roots: &Roots) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for folder in folders {
        let mut chain: Vec<&Path> = Path::new(folder)
            .ancestors()
            .take_while(|dir| roots.allows(dir))
            .collect();
        chain.reverse();
        for dir in chain {
            if seen.insert(dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    dirs
}

fn load_instructions(
    folders: &[String],
    data_dir: &Path,
    roots: &Roots,
    skipped: &mut Vec<String>,
) -> Vec<LoadedFile> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut left = MAX_TOTAL_CHARS;
    for dir in instruction_dirs(folders, roots) {
        let path = match first_instruction_file(&dir) {
            Ok(Some(path)) => path,
            Ok(None) => continue,
            Err(why) => {
                skipped.push(why);
                continue;
            }
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let shown = path.display().to_string();
        let read = in_scope(&path, data_dir, roots)
            .and_then(|()| read_text(&path, MAX_FILE_CHARS * 4 + 3));
        let (text, more) = match read {
            Ok(read) => read,
            Err(why) => {
                skipped.push(format!("{shown}: {why}"));
                continue;
            }
        };
        let text = text.strip_prefix(|c| u32::from(c) == BOM).unwrap_or(&text);
        // A file past the total cap is still listed, as just its marker, so the model and the
        // user both see that it exists.
        let room = left.min(MAX_FILE_CHARS);
        let (kept, cut) = match text.char_indices().nth(room) {
            Some((end, _)) => (&text[..end], true),
            None => (text, more),
        };
        let marker = if !cut {
            String::new()
        } else if room < MAX_FILE_CHARS {
            format!(
                "\n[cut: the instruction files are longer than {MAX_TOTAL_CHARS} characters in all]"
            )
        } else {
            format!("\n[cut: this file is longer than {MAX_FILE_CHARS} characters]")
        };
        left -= kept.chars().count();
        files.push(LoadedFile {
            path: shown,
            text: format!("{kept}{marker}"),
            cut,
        });
    }
    files
}

/// The first of `INSTRUCTION_NAMES` that is a file in `dir`, if any. Only a directory that can't
/// be looked into is an error: a missing file is normal.
fn first_instruction_file(dir: &Path) -> Result<Option<PathBuf>, String> {
    for name in INSTRUCTION_NAMES {
        let path = dir.join(name);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => return Ok(Some(path)),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("{}: {err}", path.display())),
        }
    }
    Ok(None)
}

fn load_skills(
    folders: &[String],
    data_dir: &Path,
    roots: &Roots,
    skipped: &mut Vec<String>,
) -> Vec<SkillRef> {
    let mut skills: Vec<SkillRef> = Vec::new();
    let mut names = HashSet::new();
    for folder in folders {
        let mut found = Vec::new();
        for [parent, skills_dir] in SKILL_DIRS {
            skills_in(
                &Path::new(folder).join(parent).join(skills_dir),
                data_dir,
                roots,
                &mut found,
                skipped,
            );
        }
        found.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
        for skill in found {
            if names.contains(&skill.name) {
                skipped.push(format!(
                    "{}: a skill named {} is already listed",
                    skill.path, skill.name
                ));
            } else {
                names.insert(skill.name.clone());
                skills.push(skill);
            }
        }
    }
    skills
}

/// The skills in `dir`, one level down: each subdirectory with a `SKILL.md`. A missing `dir` is
/// normal; anything else that can't be used goes to `skipped`.
fn skills_in(
    dir: &Path,
    data_dir: &Path,
    roots: &Roots,
    found: &mut Vec<SkillRef>,
    skipped: &mut Vec<String>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            skipped.push(format!("{}: {err}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                skipped.push(format!("{}: {err}", dir.display()));
                continue;
            }
        };
        let path = entry.path().join("SKILL.md");
        if !path.is_file() {
            continue;
        }
        let shown = path.display().to_string();
        let parsed = in_scope(&path, data_dir, roots)
            .and_then(|()| read_text(&path, MAX_FRONTMATTER_BYTES))
            .and_then(|(text, _)| frontmatter_name_and_description(&text));
        match parsed {
            Ok((name, description)) => found.push(SkillRef {
                name,
                description,
                path: shown,
            }),
            Err(why) => skipped.push(format!("{shown}: {why}")),
        }
    }
}

/// Whether `path` may be read: where it leads (a link is followed) is under the shared roots,
/// outside the data directory, and not a name the file tools protect (`fs_scope::is_protected`,
/// judged on the whole resolved path). Those would only ask before a read; here nobody would be
/// asked before the text went into the prompt, so they are skipped. The error is the reason.
fn in_scope(path: &Path, data_dir: &Path, roots: &Roots) -> Result<(), String> {
    let resolved = dunce::canonicalize(path).map_err(|err| err.to_string())?;
    if resolved.starts_with(data_dir) {
        return Err("inside the daemon's data directory".to_owned());
    }
    if !roots.allows(&resolved) {
        return Err("leads outside the shared folders".to_owned());
    }
    if fs_scope::is_protected(&resolved) {
        return Err("leads to a file that usually holds secrets".to_owned());
    }
    Ok(())
}

/// Up to `max_bytes` of `path` as text, and whether the file went on past them; the error is the
/// reason it can't be used. A multi-byte character cut by `max_bytes` is dropped.
fn read_text(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(max_bytes as u64 + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("can't be read: {err}"))?;
    let more = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    let not_utf8 = || "isn't valid UTF-8".to_owned();
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) if more && err.utf8_error().error_len().is_none() => {
            let valid = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| not_utf8())?
        }
        Err(_) => return Err(not_utf8()),
    };
    Ok((text, more))
}

/// A Markdown file's frontmatter (between a first line `---` and the next one): its top-level keys
/// with their values, in the file's order, and the text after it.
#[derive(Debug, PartialEq)]
pub struct Frontmatter {
    pub keys: Vec<(String, String)>,
    pub body: String,
}

impl Frontmatter {
    /// The value of `key`; the last one when the file repeats it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.keys
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    }
}

/// `text`'s frontmatter, or why it has none. A small reader: plain, single- and double-quoted
/// values, plain values continued on indented lines, and block scalars (`>` folded, joining lines
/// with spaces; `|` literal, keeping line breaks). Other YAML features aren't read: a list under a
/// key comes back as its lines joined, as a plain value continued would.
pub fn frontmatter(text: &str) -> Result<Frontmatter, String> {
    let text = text.strip_prefix(|c| u32::from(c) == BOM).unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let line_of = |line: &'_ str| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line).to_owned()
    };
    let Some(first) = lines.next() else {
        return Err("no frontmatter (the file must start with ---)".to_owned());
    };
    if line_of(first).trim_end() != "---" {
        return Err("no frontmatter (the file must start with ---)".to_owned());
    }
    let mut front: Vec<String> = Vec::new();
    let mut read = first.len();
    let mut body_at = None;
    for line in lines {
        read += line.len();
        let line = line_of(line);
        if line.trim_end() == "---" {
            body_at = Some(read);
            break;
        }
        front.push(line);
    }
    let Some(body_at) = body_at else {
        return Err("the frontmatter isn't closed with ---".to_owned());
    };

    let mut keys = Vec::new();
    let mut at = 0;
    while at < front.len() {
        let line = &front[at];
        at += 1;
        let indented = |line: &str| line.starts_with([' ', '\t']);
        if indented(line) {
            continue;
        }
        let mut rest = Vec::new();
        while at < front.len() && (front[at].trim().is_empty() || indented(&front[at])) {
            rest.push(front[at].as_str());
            at += 1;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        keys.push((key.trim().to_owned(), scalar(value, &rest)));
    }
    Ok(Frontmatter {
        keys,
        body: text[body_at..].to_owned(),
    })
}

/// The `name` and `description` in a `SKILL.md`'s frontmatter (`frontmatter`), or why they can't
/// be had. Other keys are ignored. The description is cut at `MAX_DESCRIPTION_CHARS`.
pub fn frontmatter_name_and_description(text: &str) -> Result<(String, String), String> {
    let front = frontmatter(text)?;
    let name = front.get("name").filter(|name| !name.is_empty());
    let description = front
        .get("description")
        .filter(|description| !description.is_empty());
    let (name, description) = (name.map(str::to_owned), description.map(str::to_owned));
    match (name, description) {
        (Some(name), Some(description)) => {
            let description = match description.char_indices().nth(MAX_DESCRIPTION_CHARS) {
                Some((end, _)) => description[..end].trim_end().to_owned(),
                None => description,
            };
            Ok((name, description))
        }
        (None, None) => Err("the frontmatter has no name and no description".to_owned()),
        (None, _) => Err("the frontmatter has no name".to_owned()),
        (_, None) => Err("the frontmatter has no description".to_owned()),
    }
}

/// A key's value: what follows its colon, `first`, and the indented `rest` lines under it.
fn scalar(first: &str, rest: &[&str]) -> String {
    let first = first.trim();
    let indicator = first.chars().next().filter(|c| matches!(c, '>' | '|'));
    if let Some(indicator) = indicator {
        let body: Vec<&str> = rest
            .iter()
            .copied()
            .skip_while(|line| line.trim().is_empty())
            .collect();
        return if indicator == '>' {
            body.iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            let indent = body
                .iter()
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.len() - line.trim_start().len())
                .min()
                .unwrap_or(0);
            let lines: Vec<&str> = body
                .iter()
                .map(|line| line.get(indent..).unwrap_or("").trim_end())
                .collect();
            lines.join("\n").trim().to_owned()
        };
    }
    if let Some(inner) = first
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return unescape_double(inner).trim().to_owned();
    }
    if let Some(inner) = first
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return inner.replace("''", "'").trim().to_owned();
    }
    // A plain value ends at a comment (` #`) and may continue on the indented lines under it.
    let mut parts = vec![first];
    parts.extend(rest.iter().map(|line| line.trim()));
    let joined = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match joined.find(" #") {
        Some(at) => joined[..at].trim_end().to_owned(),
        None => joined,
    }
}

/// A double-quoted value's `\"`, `\\` and `\n`; any other backslash stays as written.
fn unescape_double(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree to read under `top`, the only shared root (files in the real directories above
    /// the temp dir must not matter): `top` (any folder above the chat folders), `top/ws` and `top/ws2`, and the
    /// serving program's `data` directory beside `top`; all resolved.
    struct Tree {
        _root: tempfile::TempDir,
        top: PathBuf,
        data: PathBuf,
    }

    fn tree() -> Tree {
        let root = tempfile::tempdir().unwrap();
        for dir in ["top/ws", "top/ws2", "data"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let root_path = dunce::canonicalize(root.path()).unwrap();
        Tree {
            top: root_path.join("top"),
            data: root_path.join("data"),
            _root: root,
        }
    }

    fn put(path: &Path, content: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn s(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    fn load_all(tree: &Tree, folders: &[&Path]) -> LoadedContext {
        let folders: Vec<String> = folders.iter().map(|folder| s(folder)).collect();
        load(&folders, &tree.data, &Roots::Under(vec![tree.top.clone()])).unwrap()
    }

    #[test]
    fn instructions_are_read_outermost_first_and_agents_md_wins_over_claude_md() {
        let t = tree();
        let ws = t.top.join("ws");
        put(&t.top.join("AGENTS.md"), "top");
        put(&ws.join("AGENTS.md"), "ws agents");
        put(&ws.join("CLAUDE.md"), "ws claude");
        put(&t.top.join("ws2").join("CLAUDE.md"), "ws2 claude");

        let context = load_all(&t, &[&ws]);
        let in_tree: Vec<&str> = context
            .instructions
            .iter()
            .filter(|file| file.path.starts_with(&s(&t.top)))
            .map(|file| file.text.as_str())
            .collect();
        assert_eq!(in_tree, ["top", "ws agents"]);
        assert!(context.skipped.is_empty(), "{:?}", context.skipped);

        let context = load_all(&t, &[&t.top.join("ws2")]);
        let in_tree: Vec<&str> = context
            .instructions
            .iter()
            .filter(|file| file.path.starts_with(&s(&t.top)))
            .map(|file| file.text.as_str())
            .collect();
        assert_eq!(in_tree, ["top", "ws2 claude"]);
    }

    #[test]
    fn two_folders_sharing_an_ancestor_list_it_once() {
        let t = tree();
        put(&t.top.join("AGENTS.md"), "top");
        put(&t.top.join("ws").join("AGENTS.md"), "one");
        put(&t.top.join("ws2").join("AGENTS.md"), "two");
        let context = load_all(&t, &[&t.top.join("ws"), &t.top.join("ws2")]);
        let in_tree: Vec<&str> = context
            .instructions
            .iter()
            .filter(|file| file.path.starts_with(&s(&t.top)))
            .map(|file| file.text.as_str())
            .collect();
        assert_eq!(in_tree, ["top", "one", "two"]);
    }

    #[test]
    fn the_walk_up_stops_at_the_edge_of_the_shared_roots() {
        let t = tree();
        let shared = t.top.join("ws");
        put(&t.top.join("AGENTS.md"), "above the root");
        put(&shared.join("AGENTS.md"), "root");
        put(&shared.join("sub").join("AGENTS.md"), "sub");
        let roots = Roots::Under(vec![shared.clone()]);
        let context = load(&[s(&shared.join("sub"))], &t.data, &roots).unwrap();
        let all: Vec<&str> = context
            .instructions
            .iter()
            .map(|file| file.text.as_str())
            .collect();
        assert_eq!(all, ["root", "sub"]);
        // Not looked at at all, so not reported either.
        assert!(context.skipped.is_empty(), "{:?}", context.skipped);
    }

    #[test]
    fn a_folder_that_isnt_shared_is_refused() {
        let t = tree();
        let roots = Roots::Under(vec![t.top.join("ws2")]);
        let why = load(&[s(&t.top.join("ws"))], &t.data, &roots).unwrap_err();
        assert!(why.contains("isn't shared on this machine"), "{why}");
        // Nor one reached from a shared folder with `..`: its type files' names stay unsaid.
        put(
            &t.top.join("ws").join(".claude/agents/private-name.md"),
            "x",
        );
        let around = format!("{}/../ws", s(&t.top.join("ws2")));
        let why = load(&[around], &t.data, &roots).unwrap_err();
        assert!(why.contains("isn't shared on this machine"), "{why}");
    }

    #[test]
    fn nothing_inside_the_data_directory_is_read() {
        let t = tree();
        put(&t.data.join("AGENTS.md"), "secret");
        put(
            &t.data.join("skills").join("x").join("SKILL.md"),
            "---\nname: x\ndescription: y\n---",
        );
        let context = load(&[s(&t.data)], &t.data, &Roots::All).unwrap();
        assert!(context.instructions.is_empty());
        assert!(context.skills.is_empty());
        assert!(context.skipped.iter().all(|why| !why.contains("secret")));
        assert!(
            context
                .skipped
                .iter()
                .any(|why| why.contains("data directory")),
            "{:?}",
            context.skipped
        );
    }

    /// What really is inside a protected directory, or has a protected name, is skipped, as the
    /// data directory is: a repo's `AGENTS.md` may be a link to `~/.ssh/id_ed25519` or a `.env`,
    /// and reading it into the prompt would send it to the model without asking anyone.
    #[test]
    fn nothing_that_leads_to_a_protected_name_is_read() {
        let t = tree();
        let ws = t.top.join(".ssh").join("ws");
        put(&ws.join("AGENTS.md"), "secret");
        put(
            &ws.join(".agents").join("skills").join("x").join("SKILL.md"),
            "---\nname: x\ndescription: secret\n---",
        );
        let context = load_all(&t, &[&ws]);
        assert!(
            context.instructions.is_empty(),
            "{:?}",
            context.instructions
        );
        assert!(context.skills.is_empty());
        let protected: Vec<&String> = context
            .skipped
            .iter()
            .filter(|why| why.contains("usually holds secrets"))
            .collect();
        assert_eq!(protected.len(), 2, "{:?}", context.skipped);
        assert!(context.skipped.iter().all(|why| !why.contains("secret\"")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_protected_file_is_not_read() {
        let t = tree();
        let ws = t.top.join("ws");
        let env = t.top.join("ws2").join(".env");
        put(&env, "API_KEY=secret");
        std::os::unix::fs::symlink(&env, ws.join("AGENTS.md")).unwrap();
        let context = load_all(&t, &[&ws]);
        assert!(
            context.instructions.is_empty(),
            "{:?}",
            context.instructions
        );
        assert!(
            context
                .skipped
                .iter()
                .any(|why| why.contains("AGENTS.md") && why.contains("usually holds secrets")),
            "{:?}",
            context.skipped
        );
    }

    #[test]
    fn a_file_over_the_cap_is_cut_on_a_character_with_a_marker() {
        let t = tree();
        let ws = t.top.join("ws");
        put(&ws.join("AGENTS.md"), "é".repeat(MAX_FILE_CHARS + 5));
        let context = load_all(&t, &[&ws]);
        let file = context
            .instructions
            .iter()
            .find(|file| file.path.starts_with(&s(&ws)))
            .unwrap();
        assert!(file.cut);
        let (kept, marker) = file.text.split_once('\n').unwrap();
        assert_eq!(kept.chars().count(), MAX_FILE_CHARS);
        assert!(marker.contains("longer than 32000 characters"), "{marker}");

        // Exactly at the cap is not a cut.
        put(&ws.join("AGENTS.md"), "é".repeat(MAX_FILE_CHARS));
        let context = load_all(&t, &[&ws]);
        let file = context
            .instructions
            .iter()
            .find(|file| file.path.starts_with(&s(&ws)))
            .unwrap();
        assert!(!file.cut);
        assert_eq!(file.text.chars().count(), MAX_FILE_CHARS);
    }

    #[test]
    fn instruction_files_together_stop_at_the_total_cap() {
        let t = tree();
        let deep = t.top.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        for dir in [&t.top, &t.top.join("a"), &deep] {
            put(&dir.join("AGENTS.md"), "x".repeat(MAX_FILE_CHARS - 1_000));
        }
        let context = load_all(&t, &[&deep]);
        let ours: Vec<&LoadedFile> = context
            .instructions
            .iter()
            .filter(|file| file.path.starts_with(&s(&t.top)))
            .collect();
        assert_eq!(ours.len(), 3);
        assert!(!ours[0].cut && !ours[1].cut);
        // The third file gets what is left of the total.
        assert!(ours[2].cut);
        let (kept, marker) = ours[2].text.split_once('\n').unwrap();
        assert_eq!(
            kept.chars().count(),
            MAX_TOTAL_CHARS - 2 * (MAX_FILE_CHARS - 1_000)
        );
        assert!(marker.contains("in all"), "{marker}");

        // A file after the cap is still listed, as its marker alone.
        let folders = [s(&deep), s(&t.top.join("ws"))];
        put(&t.top.join("ws").join("AGENTS.md"), "late");
        let context = load(&folders, &t.data, &Roots::Under(vec![t.top.clone()])).unwrap();
        let late = context
            .instructions
            .iter()
            .find(|file| {
                file.path.ends_with("ws\\AGENTS.md") || file.path.ends_with("ws/AGENTS.md")
            })
            .unwrap();
        assert!(late.cut);
        assert!(late.text.starts_with('\n') && late.text.contains("in all"));
    }

    #[test]
    fn a_leading_byte_order_mark_is_dropped_and_bad_utf8_is_reported() {
        let t = tree();
        let ws = t.top.join("ws");
        put(
            &ws.join("AGENTS.md"),
            [&[0xEF, 0xBB, 0xBF][..], b"hello"].concat(),
        );
        let context = load_all(&t, &[&ws]);
        assert!(context.instructions.iter().any(|file| file.text == "hello"));

        put(&ws.join("AGENTS.md"), [0xFF, 0xFE, 0x00]);
        let context = load_all(&t, &[&ws]);
        assert!(
            context
                .instructions
                .iter()
                .all(|file| !file.path.starts_with(&s(&ws)))
        );
        assert!(
            context
                .skipped
                .iter()
                .any(|why| why.contains("AGENTS.md") && why.contains("UTF-8")),
            "{:?}",
            context.skipped
        );
    }

    #[test]
    fn agent_type_files_are_sent_whole_and_what_cant_be_is_skipped() {
        let t = tree();
        let ws = t.top.join("ws");
        put(
            &ws.join(".claude/agents/committer.md"),
            "---\nname: committer\n---\nMine.",
        );
        put(
            &ws.join(".agents/agents/reviewer.md"),
            "---\nname: reviewer\n---\nLook.",
        );
        put(&ws.join(".agents/agents/notes.txt"), "not a type");
        put(
            &ws.join(".agents/agents/huge.md"),
            "x".repeat(MAX_TYPE_BYTES + 1),
        );
        let context = load_all(&t, &[&ws]);
        let sent: Vec<(String, &str)> = context
            .agent_types
            .iter()
            .map(|file| {
                let name = Path::new(&file.path).file_name().unwrap();
                (name.to_string_lossy().into_owned(), file.text.as_str())
            })
            .collect();
        assert_eq!(
            sent,
            [
                ("reviewer.md".to_owned(), "---\nname: reviewer\n---\nLook."),
                (
                    "committer.md".to_owned(),
                    "---\nname: committer\n---\nMine."
                ),
            ]
        );
        let skipped = |name: &str, why: &str| {
            context
                .skipped
                .iter()
                .any(|line| line.contains(name) && line.contains(why))
        };
        assert!(
            skipped("huge.md", "longer than 128 KB"),
            "{:?}",
            context.skipped
        );
        // An answer without types reads with none.
        let without: LoadedContext =
            serde_json::from_str(r#"{"instructions":[],"skills":[],"skipped":[]}"#).unwrap();
        assert!(without.agent_types.is_empty());
    }

    fn skill(t: &Tree, folder: &str, dir: &str, text: &str) {
        put(&t.top.join(folder).join(dir).join("SKILL.md"), text);
    }

    #[test]
    fn frontmatter_gives_every_key_in_order_and_the_text_after_it() {
        let front = frontmatter(
            "---\r\nname: committer\r\ntools: files_read, shell_run\r\nlist:\r\n  - a\r\n  - b\r\n\
             name: again\r\n---\r\nRead the log.\r\n\r\nThen commit.\r\n",
        )
        .unwrap();
        let keys: Vec<(&str, &str)> = front
            .keys
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            keys,
            [
                ("name", "committer"),
                ("tools", "files_read, shell_run"),
                ("list", "- a - b"),
                ("name", "again"),
            ]
        );
        assert_eq!(front.get("name"), Some("again"), "the last one wins");
        assert_eq!(front.body, "Read the log.\r\n\r\nThen commit.\r\n");
        assert_eq!(frontmatter("---\nname: x\n---").unwrap().body, "");
        assert!(frontmatter("").is_err() && frontmatter("name: x\n").is_err());
    }

    #[test]
    fn skills_are_read_from_both_folders_in_every_scalar_style() {
        let t = tree();
        skill(
            &t,
            "ws",
            ".agents/skills/plain",
            "---\nname: plain\ndescription: Does a thing # not this\nother: x\n---\nbody",
        );
        skill(
            &t,
            "ws",
            ".agents/skills/quoted",
            "---\nname: \"quoted\"\ndescription: 'It''s \"fine\"'\n---\n",
        );
        skill(
            &t,
            "ws",
            ".claude/skills/folded",
            "---\nname: folded\ndescription: >\n  one\n  two\n\n  three\nnext: y\n---\n",
        );
        skill(
            &t,
            "ws",
            ".claude/skills/literal",
            "---\r\nname: literal\r\ndescription: |-\r\n  line one\r\n    indented\r\n  line two\r\n---\r\n",
        );
        skill(
            &t,
            "ws",
            ".claude/skills/continued",
            "---\nname: continued\ndescription: starts here\n  and goes on\n---\n",
        );
        put(
            &t.top.join("ws").join(".agents/skills/not-a-skill.txt"),
            "x",
        );

        let context = load_all(&t, &[&t.top.join("ws")]);
        assert!(context.skipped.is_empty(), "{:?}", context.skipped);
        let got: Vec<(&str, &str)> = context
            .skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.description.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("continued", "starts here and goes on"),
                ("folded", "one two three"),
                ("literal", "line one\n  indented\nline two"),
                ("plain", "Does a thing"),
                ("quoted", "It's \"fine\""),
            ]
        );
        assert!(context.skills[0].path.ends_with("SKILL.md"));
    }

    #[test]
    fn a_skill_without_a_name_or_description_is_skipped_with_a_reason() {
        let t = tree();
        skill(
            &t,
            "ws",
            ".agents/skills/nodesc",
            "---\nname: nodesc\n---\n",
        );
        skill(
            &t,
            "ws",
            ".agents/skills/empty",
            "---\nname: empty\ndescription: \"\"\n---\n",
        );
        skill(
            &t,
            "ws",
            ".agents/skills/noname",
            "---\ndescription: d\n---\n",
        );
        skill(&t, "ws", ".agents/skills/nofront", "just text");
        skill(
            &t,
            "ws",
            ".agents/skills/open",
            "---\nname: open\ndescription: d\n",
        );
        let context = load_all(&t, &[&t.top.join("ws")]);
        assert!(context.skills.is_empty());
        assert_eq!(context.skipped.len(), 5, "{:?}", context.skipped);
        let has = |dir: &str, why: &str| {
            context
                .skipped
                .iter()
                .any(|line| line.contains(dir) && line.contains(why))
        };
        assert!(has("nodesc", "no description"));
        assert!(has("empty", "no description"));
        assert!(has("noname", "no name"));
        assert!(has("nofront", "no frontmatter"));
        assert!(has("open", "isn't closed"));
    }

    #[test]
    fn a_long_description_is_cut_and_a_repeated_name_is_skipped() {
        let t = tree();
        let long = "d".repeat(MAX_DESCRIPTION_CHARS + 10);
        skill(
            &t,
            "ws",
            ".agents/skills/a",
            &format!("---\nname: same\ndescription: {long}\n---\n"),
        );
        skill(
            &t,
            "ws",
            ".claude/skills/a",
            "---\nname: same\ndescription: other\n---\n",
        );
        skill(
            &t,
            "ws2",
            ".agents/skills/b",
            "---\nname: same\ndescription: third\n---\n",
        );
        let context = load_all(&t, &[&t.top.join("ws"), &t.top.join("ws2")]);
        assert_eq!(context.skills.len(), 1);
        assert_eq!(
            context.skills[0].description.chars().count(),
            MAX_DESCRIPTION_CHARS
        );
        assert!(context.skills[0].path.contains(".agents"));
        assert_eq!(context.skipped.len(), 2, "{:?}", context.skipped);
        assert!(
            context
                .skipped
                .iter()
                .all(|why| why.contains("a skill named same is already listed"))
        );
    }

    #[test]
    fn skills_are_only_looked_for_in_the_chat_folders_not_above_them() {
        let t = tree();
        skill(
            &t,
            "",
            ".agents/skills/above",
            "---\nname: above\ndescription: d\n---\n",
        );
        skill(
            &t,
            "ws",
            ".agents/skills/here",
            "---\nname: here\ndescription: d\n---\n",
        );
        let context = load_all(&t, &[&t.top.join("ws")]);
        let names: Vec<&str> = context
            .skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        assert_eq!(names, ["here"]);
    }
}
