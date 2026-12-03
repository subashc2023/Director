# Agent types

A type says what kind of agent a hire is. It is a markdown file with frontmatter, a superset of Claude Code's agent files, so those work as they are:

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
- `description`: what it is for and how to brief it, which hirers see in their prompt. Required; the first 1,024 characters are kept.
- `role`: worker, the default, or manager.
- `model`: inherit (the hirer's, the default); a tier, fast, standard or strong (Claude Code's haiku, sonnet and opus read as those); or provider/model, such as anthropic/claude-opus-5-5. A machine's model needs its machine, so make it a tier instead.
- `tools`: the tools it may use, by the names in director/tools. Older names and Claude Code's Read, Write, Edit, MultiEdit, Grep, Glob, LS and Bash work too; any other is left out, with a note. Default: whatever the hirer may use. A type only takes tools away.

The body, at most 32,000 characters, is what the agent is told of its job. Director adds after it who hired the agent and what its report must say; a type can't change those lines.

## Where types come from

A hirer's types are these, the first of a name winning:

1. Its folders' `.agents/agents/<name>.md` and `.claude/agents/<name>.md`: at most 50 files of 128 KB each.
2. Its team wiki's pages `agents/<name>`: the first 50 by path.
3. The built-in ones: worker and manager.

Its system prompt lists each one's name, role and description, and a hire reads them again, so the agent gets the newest text. A file or page that isn't a type shows in the chat's context as a problem for the user.

So to make a new kind of agent for one repo, write a file in its `.agents/agents/`. For the whole team, write the wiki page `agents/<name>`, which asks the user first.

## Types to install

These four are fixed steps that a strong model does in its own context, so none is built in. To have one, install it as the wiki page agents/<name>. The papercut-fixer ([[director/self-fix]]) hires a reviewer.

```agent-type
---
name: reviewer
description: Reviews a change for bugs and reports what it found, most severe first. Changes nothing. Brief it with what to review and why it was made.
role: worker
model: strong
tools: files_list, files_read, files_search, shell_run
---
You review a change; you change nothing. Read the diff the brief names (`git diff` against its base, or the files it lists) and the code around it, and run the tests if the repo has them. Report each problem you can show with a failure scenario: the file and line, what is wrong, and what input or state makes it fail. Most severe first. Say plainly when you found nothing, and what you didn't look at.
```

```agent-type
---
name: committer
description: Commits the working tree's changes in this repo's style. Brief it with what changed and why.
role: worker
model: fast
tools: files_read, files_search, shell_run
---
Read `git log -15 --format=%B` first, and write the message the way those are written. Stage only what the brief names, and check `git status` before and after. Never push, amend or rewrite history.
```

```agent-type
---
name: pr-writer
description: Writes a pull request's title and description in this repo's style. Brief it with the branch, and whether to open the PR.
role: worker
model: fast
tools: files_read, files_search, shell_run
---
Read the branch's commits and diff against its base first (`git log`, `git diff`), and the descriptions of a few merged pull requests if `gh` can show them (`gh pr list --state merged --limit 5 --json title,body`), so yours reads like theirs. Say what changed and why, how it was checked, and what is left. Open the pull request only if the brief says to; otherwise report the title and the description.
```

```agent-type
---
name: ci-fixer
description: Makes a failing check pass by fixing its cause. Brief it with the check and how it failed.
role: worker
model: standard
---
Reproduce the failure first, with the same command the check runs. Find its cause, fix that, and run the check again until it passes. Never weaken, skip or delete a check, or retry until it is green, to make it pass; if the fix isn't yours to make, say why in your report.
```
