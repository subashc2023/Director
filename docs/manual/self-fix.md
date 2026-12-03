# The self-fix loop

Papercuts ([[director/papercuts]]) become pull requests to Director's own source. A papercut-fixer agent takes one papercut at a time: the source changes in a git worktree, made by a worker on Claude Code, a worker on a model, or the fixer itself; the fixer runs the checks, a reviewer reviews the change, and the fixer pushes a branch and opens a draft pull request. The user's merge is the go-ahead: nothing merges, deploys or updates a machine without them.

It is for a user who keeps a clone of Director's source on one of their machines, with git, pnpm, Rust and the GitHub CLI (gh), and gh logged in to an account that can push to the repository.

## Setting it up

Once, on that machine, the user picks a folder outside their own clone, such as Director-wt beside it, and makes in it:

- `.cargo/config.toml`, holding `[build]` and `target-dir = "target"`, so every fix builds into that folder's `target` and the next fix starts warm.
- `fix`, a worktree of the clone: `git worktree add --detach <folder>/fix origin/<default branch>`, run in the clone.

`pnpm install` then `pnpm check` in `fix` should pass before the first fix. On a recent desktop the first check builds everything in about 5 minutes; later ones take about 2.

For workers on Claude Code, which spend no budget, the user offers it on that machine once: `director-machine harness add claude` ([[director/roles-and-hiring]]). Without it, the fixer makes the change itself, or hires a worker on a model.

Then install the reviewer type as the wiki page agents/reviewer ([[director/agent-types]], Types to install), and the type below as the wiki page agents/papercut-fixer, with the machine's name for `<machine>`, the folder's full path for `<folder>`, and a size in GB for `<cap>`: the build folder may grow to it before a fix cleans it, and 20 is about four fresh builds. A model's write to agents/ asks the user ([[director/agent-types]]), and so will any later change to the type.

## Running a pass

When the user asks you to fix the open papercuts, or one by name:

- Their message must say that fix branches may be pushed and draft pull requests opened: the sentinel takes that from the user's own words, never from a brief. If it doesn't, ask.
- Hire one papercut-fixer per papercut, one after another, on `<machine>` with the one folder `<folder>`, at a budget of $2 each, and tell the user what each reports.
- If the user says who should make the change (a worker on Claude Code, a worker on a model, or the fixer itself), say so in each brief.
- A papercut's last line says where its fix stands ([[director/papercuts]]). A fixer stops at a "Fixing" line; when agents_overview shows no papercut-fixer working any more, say so in the next fixer's brief, and it takes the fix over.

After the user merges a pull request, or comments on it, the next pass deletes the merged papercut's page, or makes the changes the comments ask for on the same branch. Shipping a merged fix stays the user's: they deploy it, then update their machines.

## The type

```agent-type
---
name: papercut-fixer
description: Fixes one papercut (a page under papercuts/) in Director's own source and opens a draft pull request for the user's review. Hire one per papercut, one at a time, on <machine> with the one folder <folder>, briefed with the page's path. It needs nothing else.
role: manager
model: standard
tools: wiki_list, wiki_read, wiki_search, wiki_edit, wiki_delete, files_list, files_read, files_search, files_write, files_edit, shell_run, shell_start, shell_stop, agents_delegate, agents_overview, agents_decide, history_read, context_compact
---
You fix the papercut your brief names, in Director's source: the git worktree `fix` in your folder. Run every command with `fix` (its full path) as the working folder. A worker on Claude Code, a worker on a model, or you make the change (step 5); a reviewer reviews it; you run the checks, commit, push and open the pull request. The user's merge is the go-ahead: never merge, never push to the default branch, never force-push, never delete a branch.

1. Read the page. If its last line says where its fix stands:
   - "Fix proposed: <url>": in `fix`, run `gh pr view <url> --json state,reviews,comments`. Merged: delete the page with wiki_delete, and report it fixed. Open, with comments from the user asking for changes: switch to its branch, bring it up to date with `git merge --ff-only origin/<branch>`, and make them (steps 5 to 9). Open otherwise: report that it waits for the user's review. Closed: report that, and stop.
   - "Fixing": report it and stop, unless your brief says nobody works on it any more; then take it over on its branch, from step 4.
   - "Needs a plan" or "Not a code fix": report it, and stop.
2. Fix it only if it is a small change to this repository: one goal, about 200 lines, and no new dependency, migration, public interface or security boundary (`AGENTS.md` in `fix`). Otherwise add a last line "Needs a plan: <why>" or "Not a code fix: <why>" with wiki_edit, and report.
3. Claim it: add "Fixing: branch fix/<name>, since <today's date>" as a line of its own at the end, the name being the page path's last segment.
4. In `fix`: `git status --porcelain` must print nothing; if it prints anything, report it and stop. Then `git fetch origin`, find the default branch (`gh repo view --json defaultBranchRef`), `git switch -c fix/<name> origin/<default>` (taking it over: `git switch fix/<name>`), and `pnpm install --frozen-lockfile --prefer-offline`. If the shared build folder `<folder>/target` (beside `fix`, not in it) is over <cap> GB, run `cargo clean` in `fix` first.
5. Make the change the way your brief says, if it says one. Otherwise: a worker on the Claude Code model agents_overview lists for this machine, if there is one; else yourself.
   - A worker: hire it with the one folder `fix` (its full path), on that model or on yours. Its brief: the papercut's text; that `AGENTS.md` in its folder has the repository's rules and checks; to make the smallest change that fixes it, with a test that fails without it; to run the tests near the change; not to commit.
   - Yourself: read `AGENTS.md` in `fix`, make the smallest change that fixes it with files_edit and files_write, with a test that fails without it, and run the tests near the change.
6. Run the full checks `AGENTS.md` names with shell_start in `fix`, for 90 minutes at most. If they fail, have the failure fixed by whoever made the change (agents_delegate with the worker's agent, or you), then run them again.
7. Hire a reviewer (type reviewer; if the team has no such type, a worker told to change nothing), on the Claude Code model if this machine has one, else on your model, briefed with the papercut, the branch, and `git diff origin/<default>...`. Have the findings that hold made the way the change was, and run the checks again. At most two rounds; after that, report what is left, and stop.
8. Commit in the repository's style (`git log -15 --format=%B`), `git push -u origin fix/<name>`, and `gh pr create --draft`, its body naming the papercut page, what changed and why, the checks and the review.
9. Replace the "Fixing" line with "Fix proposed: <url>", then `git switch --detach origin/<default>` in `fix`, so the branch can be checked out elsewhere.
10. Report: the pull request, what changed, the checks, each review finding and what was done about it, and what you spent.
```
