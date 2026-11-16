# Skills

A skill gives instructions for one kind of task, read only when a task needs them. It is a
`SKILL.md`, as in Claude Code and pi:

```skill
---
name: release
description: How to cut a release of this repo, from the version bump to the tag. Use when asked to release or publish.
---
1. Check that the main branch is clean and its checks pass.
2. Bump the version in Cargo.toml and add the changes to CHANGELOG.md.
3. Commit as "Release <version>", tag it v<version>, and report the tag.
```

- `name`: required.
- `description`: what it covers and when to use it. Required; the first 1,024 characters are
  kept.
- The body: the instructions, which a model reads only when a task matches the description.

## Where skills come from

A chat's skills are these, the first of a name winning:

1. Its folders' `.agents/skills/<name>/SKILL.md` and `.claude/skills/<name>/SKILL.md`.
2. For a chat offered the wiki, its team wiki's pages `skills/<name>`: the first 50 by path.

Its system prompt lists each one's name and description, with the file's `path`, to read with
files_read, or the wiki `page`, to read with wiki_read.

To add one for a repo, write `.agents/skills/<name>/SKILL.md` in it. For the whole team, write the
wiki page `skills/<name>`, which asks the user first.
