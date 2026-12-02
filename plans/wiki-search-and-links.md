# Wiki search and links: ranked search, a link graph, and both off the writer

Status: approved 2026-12-01 ("Yes, build it"), as written: `d3-force` for the graph and `[[path]]`
the only link syntax. The user asked for it ("Yes, plan it") after choosing the wiki as a knowledge
graph with fuzzy queries, ahead of memory from past chats and without importing Wikipedia.

## The problem

- **Search is a regex over every page.** `wiki_search` lists the team's pages, reads each one and
  matches its lines (`wiki.rs`, `WikiCall::Search`). It finds a string, not a topic: "deploy"
  misses "deploying" and "release", it doesn't rank, and one typo finds nothing. Agents look
  something up by guessing patterns until one hits.
- **It runs on the writer.** Every wiki tool runs in `store_run`'s transaction, the read-only
  ones included. A team's pages may hold 128 MB (`DIRECTOR_WIKI_STORAGE_MB`), so one search can
  hold the server's only write connection for as long as the scan takes, and every turn on the
  server waits for it.
- **Pages don't link.** Nothing marks one page as pointing at another, so there is no "what links
  here", no list of pages that are wanted but missing, and no map. In the web app a markdown link
  to another page shows as plain text: only an absolute `http`, `https` or `mailto` URL becomes a
  link (`markdown.ts`'s `safeUrl`).
- **It's the base for memory.** The next plan distills past chats into pages under `memory/`,
  linked to the people, projects and machines they name. That needs ranked search to find the
  page a new fact belongs on, and links to tie the pages together.

## Goal

1. **Ranked search by words.** A new `wiki_find` tool, and a search box in the web app, return a
   team's pages best first, with a line around each match. Word forms match ("deploying" finds
   "deploy"), the last word matches as a prefix (search as you type), and a misspelled word falls
   back to the closest word the wiki holds.
2. **Links.** `[[path]]` in a page is a link to page `path`. A page knows what links to it; a write
   says which of its links lead nowhere; the web app opens a link in place and shows "Linked from".
3. **A graph view** of a team's pages and links in the web app.
4. **Reads off the writer.** `wiki_list`, `wiki_read`, `wiki_search` and `wiki_find` run on the
   read connections (`Db::read`, [read-connections](read-connections.md)).

The regex `wiki_search` stays as it is: it is the right tool for an exact string.

## Not the goal

- **Importing Wikipedia.** The models already know it, `web_search` reaches it, and a team keeps
  2,000 pages. A load check (Progress) can use a dump of it as test data on a scratch database.
- **Meaning search (embeddings).** Matching "deploy" to "release" needs an embedding model and a
  vector index; its own plan if word search turns out to miss too much.
- **Memory from past chats.** The next plan, built on this one.
- **Typed links** (Beads' "discovered-from" and the like): with the memory plan, which needs them.
- **Ranked search for `history_search`.** As [read-connections](read-connections.md) says, its own
  plan when chats outgrow regex scans.

## Design

### Search

1. **The index.** Migration 70 adds an FTS5 index over the live pages (SQLite 3.54, bundled,
   built with FTS5):

   ```sql
   CREATE VIEW wiki_live AS SELECT id, team_id, path, text FROM wiki_pages WHERE text IS NOT NULL;
   CREATE VIRTUAL TABLE wiki_fts USING fts5(team_id, path, text, content = 'wiki_live',
       content_rowid = 'id', tokenize = 'porter unicode61 remove_diacritics 2');
   CREATE VIRTUAL TABLE wiki_terms USING fts5vocab(wiki_fts, 'row');
   ```

   - **External content, from a view.** The index stores no second copy of the text: it reads
     `wiki_pages` for snippets. A deleted page keeps its row with `text` NULL, so the content is a
     view of the live pages, and the index matches it row for row. FTS5's `integrity-check` and
     `rebuild` then hold, which they don't when the triggers skip rows of the table itself (tried:
     "database disk image is malformed").
   - **Triggers keep it.** After an insert, an update of `team_id`, `path` or `text`, and a
     delete on `wiki_pages`, the old row leaves the index and the new one joins it, each only
     when its text isn't NULL. A cascade (a team deleted) fires them, as the storage triggers rely
     on ([database](../docs/architecture/database.md#triggers)). An update of `revision_bytes`
     doesn't touch the index.
   - **The migration fills it** from `wiki_live`.
2. **One team's pages.** The index holds every team's pages. A query is
   `team_id : "<team>" AND (<the words>)`, so FTS5 reads only that team's hits, and joins
   `wiki_pages` on `p.team_id = ?` as well, so a team never sees another's page even if the query
   building is wrong.
3. **The words.** `wiki::find_query` builds the FTS5 query from the user's or model's text. Never
   passed through: each word is quoted (a `"` doubled), so `OR`, `NEAR`, `*`, `^`, a column
   filter or a stray quote is just a word. A phrase in double quotes stays a phrase; the last word
   also matches as a prefix (`"rel"*`) once it has 3 characters.
4. **Ranking.** `bm25(wiki_fts, 0, 5, 1)`: a match in the path counts five times one in the text.
   At most 20 pages, each with `snippet()` around the best match.
5. **A misspelled word.** When the query finds nothing, each word that matches nothing in the team
   is swapped for the closest term in `wiki_terms` (edit distance 1 up to 5 letters, 2 beyond;
   the index keeps porter stems, so a stem is compared with the word's start of the same length;
   ties go to the term in more pages). The query runs again, and the result says what it searched
   for instead. `wiki_terms` is every team's vocabulary, so a correction is only used when it
   finds pages in this team, where the word already is.
6. **The manual.** Its nine pages are built in, not rows. `wiki_find` ranks them in Rust by how
   many of the query's words each holds and lists those that match after the team's pages.
7. **`wiki_find`** (`wiki` toolset, reads; label "Find wiki pages"): `{ query, prefix? }`.

   ```
   how/release (revision 4, 2026-11-30)
     …**Deploying** a release: run upgrade.sh, which snapshots…
   ops/rollback (revision 2, 2026-11-12)
     …if the new build fails its health check, **deploy** the last one…
   [no page has "depoly"; searched for "deploy"]
   ```

8. **For people:** `GET /api/teams/:id/wiki/find?q=&prefix=`: each hit's path, revision, last
   change and snippet, the matched words as character ranges (the web app marks them without
   HTML), and the correction if there was one.

### Links

9. **The syntax.** `[[path]]`, or `[[path|label]]` to show the label. The path is trimmed and must
   pass `check_path`; anything else stays plain text. Inside a code span or a fenced block it is
   code, not a link. Rust (`wiki::links`) and the web app's markdown parser follow the same rules,
   and each has a test of them.
10. **The table.** Migration 71:

    ```sql
    CREATE TABLE wiki_links (
        page_id INTEGER NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
        target  TEXT NOT NULL CHECK (length(target) BETWEEN 1 AND 200),
        PRIMARY KEY (page_id, target)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX wiki_links_to ON wiki_links (target, page_id);
    ```

    - A target is a path, not a page id: a link may lead to a page that doesn't exist yet, and
      starts working when someone writes it.
    - **`wiki::write` keeps it** in its transaction: it replaces the page's links with those its
      new text holds, and a delete (text NULL) leaves none. Purging a page, or deleting its team,
      cascades.
    - **Not counted** against the org's wiki limit, like the search index: both are made from the
      pages.
11. **Filling it.** SQL can't parse links, so `migrate` gains a Rust step: `BACKFILLS` lists
    `(version, fn)`, and `migrate` runs a version's step right after its SQL, in the same
    transaction. 71's step parses every live page. A new database has no pages, so it does
    nothing there. The SQL entries in `MIGRATIONS` don't change.
12. **What agents see.**
    - `wiki_read` ends a page with `[linked from: a, b, c]`, at most 20 and how many more.
    - `wiki_write` and `wiki_edit` name the links that lead nowhere: "wrote how/release:
      revision 3; it links to ops/rollback, which doesn't exist".
    - The manual (`docs/manual/wiki.md`) gives the convention: link related pages with `[[path]]`,
      and keep `index` linking to the pages that matter. Its own cross-references become links.
13. **For people:**
    - `GET .../wiki/page` adds `linked_from` and `missing` (the links that lead nowhere).
    - `GET .../wiki/graph`: every live page (path, length, last change) and every link. A link
      to a missing page is a node marked missing, and the manual's pages are nodes too.

### The web app

14. **Search.** The wiki sidebar's Filter box becomes Search. It still filters the list by path,
    and under the list, "In pages" shows `find`'s hits with their snippets, 250 ms after typing
    stops.
15. **Links in a page.** `[[path]]` renders as a link that opens the page in place
    (`wikiHref`); a link to a missing page is marked and opens the editor for a new page at that
    path. Under the page, "Linked from" lists its backlinks.
16. **The graph.** `/wiki/graph?team=`, from a "Graph" button on the wiki page.
    - Pages are dots sized by how many pages link to them, laid out by a force simulation that
      stops once it settles.
    - `index` is pinned in the middle; manual pages are grey, missing pages hollow.
    - Hovering a dot names it and lights its links; clicking it opens the page.
    - An SVG, in the app's colours, both themes.

### Reads off the writer

17. **`wiki::run` splits.** `List`, `Read`, `Search` and `Find` run on `Db::read`; their result is
    stored after, as `history_search`'s is (`tool_calls.rs`). Writes stay in `store_run`. Search
    reads the team's live pages in one query rather than a list and a read per page.

## Options that lost

- **Trigram tokenizer** instead of porter. It finds any substring and so tolerates some typos, but
  on this repo's own docs (101 files, 2.0 MB) its index is 6.1 MB against porter's 0.9 MB, it
  needs 3 characters to match anything, and it ranks by letter triples rather than words.
- **Both tokenizers**, two indexes: 7 MB for every 2 MB of pages, to catch typos the
  closest-word fallback already catches.
- **The index on `wiki_pages` itself**, skipping deleted rows in the triggers: it worked until
  FTS5's integrity check, which compares the index with every row of its content table, called the
  database malformed. A `rebuild` would have indexed the deleted pages.
- **A contentless index** (`content=''`): no shared text, so snippets would be cut in Rust. The
  view gives SQLite's own `snippet()` for free.
- **Filtering teams by joining `wiki_pages` alone:** FTS5 would find every team's hits for a
  common word, rank them all, then throw most away.
- **Markdown links (`[label](how/release)`) as wiki links:** a page about code is full of
  `[main.rs](src/main.rs)`, which is a valid path. `[[path]]` can't be mistaken.
- **Backlinks without a table:** found by searching for the path, then checking each hit's text.
  No migration, but no cheap list of missing pages or orphans, and the memory plan needs a table
  it can add typed links to.
- **A column marking pages whose links are parsed,** filled by a job at startup: a column and a
  job that outlive the one-time backfill.
- **Making `wiki_search` take `query` or `pattern`:** one tool doing two things, with two
  arguments that can't both be given. Two tools each say what they do.

## Risks

- **The index grows the disk** by about half the wikis' live text (porter, measured above). It
  isn't counted against an org's limit; hosting.md's "Sizing the disk" says so.
- **Each wiki write updates the index** in its transaction: 4 to 5 ms for a 64,000-character page
  on the Mac, by the prototype.
- **The typo fallback scans the whole vocabulary**, every team's, in Rust, only when a query
  finds nothing, on a read connection. Its time grows with the vocabulary; the load check
  measures it, and a length filter in SQL cuts it if needed.
- **The two link parsers could drift.** Each runs the same list of cases in its own tests.
- **The graph's layout at 2,000 pages** runs in the browser and could stutter while it settles;
  it settles once, then holds still.

## Decided

1. **The graph's layout:** `d3-force`, a small, maintained library that approximates far-off
   forces with a quadtree, which keeps 2,000 nodes workable; about 150 lines of our own would
   compare every pair.
2. **`[[path]]` is the only link syntax**, not markdown links to paths too.

## Progress

- [ ] Migration 70: the index, its triggers and its filling, with tests that it follows a write,
  an edit, a delete, a purge and a team's deletion (FTS5's `integrity-check` after each).
- [ ] `wiki::find` and `wiki_find`: the query building (operators and quotes in a query are words;
  another team's pages never show), ranking by path, word forms, prefixes, the manual's pages, and
  a test that the query plan uses the index.
- [ ] The closest-word fallback, with tests that it corrects a typo and never uses a word only
  another team has.
- [ ] The wiki's reads on `Db::read`, tested through `harness_on_file`.
- [ ] `GET .../wiki/find` and the sidebar's Search.
- [ ] Migration 71 and `BACKFILLS`: links kept by `write`, backlinks in `wiki_read`, missing links
  named on a write, with a test that migrating a database with pages fills its links.
- [ ] The web app: `[[path]]` links, missing ones marked, Linked from.
- [ ] `GET .../wiki/graph` and the graph view.
- [ ] A load check on a scratch database: every team at its limits from generated text, and
  optionally a Simple English Wikipedia dump (asks before downloading); index size and query
  times, recorded here.
- [ ] Docs: `architecture/wiki.md`, `architecture/database.md` (the index, the links,
  `BACKFILLS`), `hosting.md` (Sizing the disk), the manual's `wiki.md` and `tools.md`.
