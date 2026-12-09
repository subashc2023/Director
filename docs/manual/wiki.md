# The team wiki

Pages a team's people and agents share, kept by Director, so every chat in the team reaches them whatever machine it is on. Look in it before working something out again, and file what the team will want again: decisions and their reasons, how-tos, gotchas, and where things are.

- A path is lowercase letters, digits, . _ and -, in segments joined by /, at most 200 characters, such as how/release or repos/app/build.
- A page is at most 64,000 characters, and a team keeps at most 2,000 pages. An org's teams share one limit on what their wikis hold, history included ([[director/limits]]).
- Every change is a revision that names who made it: a person, or an agent's chat. A page keeps its newest 200 revisions.

## Pages with a role

- `index`: every chat offered the wiki is told it in its system prompt, at most 8,000 characters of it, and a newer revision when its system prompt is next written ([[director/compaction-and-recall]]). Keep it a short list of the pages that matter, each with a line on what it holds.
- `projects/<name>`: a project's page, kept by its manager. It holds what the project offers the other teams, its interface each with an example from a real run, and what it needs from them; the manager's working notes stay in its notes file. Its manager settles the interface there, and updates the page before it reports whenever it changed.
- Pages a brief links: the hire follows the pages its brief links, its first 8, and a later brief with links replaces them. After them it follows its hirer's: the pages the hirer follows and the projects/ pages the hirer wrote, 8 in all. Its system prompt tells them after the index, whole up to 4 pages and 16,000 characters together, and names the rest; a page's new revision writes a fresh one at its next message. So link a page in a brief rather than retell it, beside the spec the work comes from, not in its place. A chat may also wait on a page: wake_after's `page` wakes it when anyone else writes the page ([[director/tools]]).
- `agents/<name>`: the team's agent types ([[director/agent-types]]).
- `skills/<name>`: the team's skills ([[director/skills]]).
- `papercuts/<name>`: what got in an agent's way, for whoever fixes Director ([[director/papercuts]]).
- `director/`: this manual, built into Director. It can't be changed.

A model's change to `index`, `agents/` or `skills/`, a delete included, asks the user first, whatever the tool's policy: those pages change what every agent in the team is told. People change any page freely in the app's Wiki page.

## Conventions

- Look with wiki_find first: it ranks the pages holding every word you give, matches word forms (deploying finds deploy) and gets past a typo. Use wiki_search for an exact string or a pattern.
- One topic a page, at a path named for what someone would look for.
- Read a page before you change it, and change a part with wiki_edit: wiki_write replaces the whole page, and doesn't see a change made since you read it.
- Say how you know: the command that showed it, the file, the date.
- When a page is wrong, fix it; its history keeps what it said.
- When a page no longer holds, such as a papercut that is fixed, delete it with wiki_delete; its history keeps every revision.
- Link related pages with `[[path]]`, or `[[path|label]]` to show other words. Reading a page ends with the pages that link to it, and a write names its links that lead nowhere, so write those pages or fix the links.
- After adding a page, link it from `index`, and take a deleted one out.
