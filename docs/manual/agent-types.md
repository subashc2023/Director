# Agent types

A type says what kind of agent a hire is. It is a markdown file with frontmatter, a superset of
Claude Code's agent files, so those work as they are:

```agent-type
---
name: test-writer
description: Writes tests for a change and runs them. Brief it with the change, where the repo keeps its tests, and how to run them.
role: worker
model: standard
tools: files_list, files_read, files_search, files_write, files_edit, shell_run
---
You write tests for the change the brief names, in the repo's own style: read its neighboring
tests first. Run them, and make each fail once against the code before the change, so it is
known to test it. Report each test's name, what it checks, and the commands you ran.
```

- `name`: lowercase letters, digits and -, at most 64 characters. Required.
- `description`: what it is for and how to brief it, which hirers see in their prompt. Required;
  the first 1,024 characters are kept.
- `role`: worker, the default, or manager.
- `model`: inherit (the hirer's, the default); a tier, fast, standard or strong (Claude Code's
  haiku, sonnet and opus read as those); or provider/model, such as anthropic/claude-opus-5-5. A
  machine's model needs its machine, so make it a tier instead.
- `tools`: the tools it may use, by the names in director/tools. Older names and Claude Code's
  Read, Write, Edit, MultiEdit, Grep, Glob, LS and Bash work too; any other is left out, with a
  note. Default: whatever the hirer may use. A type only takes tools away.

The body, at most 32,000 characters, is what the agent is told of its job. Director adds after it
who hired the agent and what its report must say; a type can't change those lines.

## Where types come from

A hirer's types are these, the first of a name winning:

1. Its folders' `.agents/agents/<name>.md` and `.claude/agents/<name>.md`: at most 50 files of 128
   KB each.
2. Its team wiki's pages `agents/<name>`: the first 50 by path.
3. The built-in ones: worker, manager, reviewer, committer, pr-writer and ci-fixer.

Its system prompt lists each one's name, role and description, and a hire reads them again, so the
agent gets the newest text. A file or page that isn't a type shows in the chat's context as a
problem for the user.

So to make a new kind of agent for one repo, write a file in its `.agents/agents/`. For the whole
team, write the wiki page `agents/<name>`, which asks the user first.
