# Markdown in replies and the wiki

Status: **approved 2026-11-18 with all four picks, built** (steps 1-6, Progress below), **pushed
and deployed 2026-11-18** as `director-0.1.0-d1063a41fc`.

## Goal

Replies, agent briefs and reports, and wiki pages show their markdown as formatting: bold,
lists, code blocks, tables and links. Today they show the raw `**`, `-` and backticks. This is
item 9 of "What else" in `plans/superagent.md`, and the most visible gap left for v1's goal 1 ("a
harness as good as any of their other harnesses").

What doesn't change:
- what the model sees;
- the server, the API and the schema;
- the Copy buttons, which still copy the raw text.

Assumptions:
- Every provider's models write CommonMark with GitHub's extensions, so one parser fits all of
  them.
- Rendering happens in the browser only. The API keeps returning raw text, so a deploy and a
  rollback are UI-only.
- Nobody needs a reply's raw markdown on screen: Copy gives it.

## What exists today (checked in the code)

- **Replies** render as plain text:
  - stored ones in `EntryView` (`apps/web/app/conversation.tsx:1308-1325`);
  - the one streaming in, in `LiveReply` (`:1194-1208`).
  - Both are a `<div className="text">{text}</div>` under `.msg { white-space: pre-wrap }`
    (`app.css:1970-1973`).
- **Agent briefs and reports** (`AgentMessage`, `:1551-1575`): the heading links to the sender's
  chat, and the body is plain text.
- **Wiki pages** are `<pre className="wiki-text">` (`routes/wiki.tsx:124`, revisions at `:183`).
  The comments at `wiki.tsx:12-17` and `app.css:555` say markdown isn't rendered "on purpose".
  - The reason, from `plans/director-chat.md:199`: rendering "would need a dependency; it's a
    follow-up." No security decision stands against it.
- **No markdown library** is installed (`apps/web/package.json`). No code sets HTML from a
  string: there's no `dangerouslySetInnerHTML` or `innerHTML` in `apps/web/app`.
- **The page's CSP** (`crates/directord/src/http.rs:552-563`): `script-src 'self'` plus the
  hashes of the build's own inline scripts, `style-src 'self'`, `img-src 'self' data:`.
  - So an image from another site never loads, and an injected `<script>` or `onerror=` wouldn't
    run.
  - Rendering must not depend on that: the CSP is a second wall, not the first.
- **Streaming:** the daemon batches live text every 40 ms (`LIVE_BATCH`, `chat.rs:186`), so a
  streaming reply re-renders at most 25 times a second.
  - The `Conversation` component re-renders on each batch, and `EntryView` isn't memoized, so
    every stored reply re-renders with it.
  - That costs nothing today. With markdown, every stored reply would re-parse 25 times a second
    unless the renderer is memoized on its text.
- **What real replies use.** I read the box's 2026-11-18 nightly snapshot on TOWER, read-only,
  counting only (no text printed):
  - 27 replies with text, from 31 to 982 characters (mean 224);
  - 15 use `**` bold, 9 use lists and 5 use inline code;
  - none use code fences, tables, links or HTML;
  - the box has no wiki pages yet.
  - The sample is small and early. Coding agents will write fences, tables and long reports, so
    the design is sized for replies up to about 50 KB.
- **The whole UI is monospace** (`app.css:17`), and links take the surrounding color, underlined
  (`app.css:85-87`). So code is told apart by its box, not its font. The existing tokens cover
  every color, which adds no new contrast pairs to `theme-check.ts`.

## Options and pick

Markdown parsing is a solved problem (CommonMark, plus GitHub's tables, task lists and
strikethrough), so I'd use a tested parser, not write one. Nothing installed parses markdown, and
neither does the browser, so it means a new dependency. The choice is which parser, and how its
output reaches the page.

| | Packages | How it reaches the page | Safety rests on |
|---|---|---|---|
| **A. `marked`'s lexer → our own closed tree → React** (pick) | 1, no dependencies | React elements | a closed set of node types; React escapes text |
| B. `react-markdown` + `remark-gfm` | about 99 (3.3 MiB unpacked) | React elements | the library's defaults (no raw HTML, a URL filter) |
| C. `marked` or `markdown-it` → HTML → DOMPurify → `innerHTML` | 3 to 8 | a string set as HTML | the sanitizer's configuration |
| D. Our own parser | 0 | React elements | us, on a hard spec |

Package counts come from a scratch script that walked each package's dependencies on the npm
registry. They're approximate, since a caret range was taken as the latest release.

- **A (pick).**
  - `marked.lexer(text, { gfm: true, breaks: true })` gives typed tokens: tables, task lists,
    strikethrough and bare-URL links are all built in.
  - Our `parseMarkdown` turns them into a small closed tree, with no image or HTML node, and
    links only to checked URLs. A short view maps that tree to elements.
  - It's one package with no dependencies. No string ever becomes HTML.
  - Its tokens' type includes an open `Tokens.Generic` (`[index: string]: any`), for extensions
    we don't use. So the parser checks each token's `type` against the known set, and shows
    anything else as its raw text.
- **B.**
  - It's the standard React answer and safe by default.
  - But it brings about 99 packages to do what A does with one.
  - It also builds two syntax trees per render (mdast, then hast) before React's.
- **C.**
  - Safety would rest on a sanitizer's settings, through the codebase's first `innerHTML`.
  - Replacing the HTML 25 times a second while a reply streams throws away the DOM, so a
    selection in progress is lost.
- **D.** Emphasis and nested lists are exactly where hand-written parsers go wrong. No.
- **Not chosen either:** keeping plain text and special-casing only bold. That doesn't meet the
  goal.

**The version:** `marked` **18.1.3**, pinned exactly in `apps/web/package.json`, with its
integrity hash in `pnpm-lock.yaml`.
- Evidence it's the real package: published by the markedjs maintainers from
  `github.com/markedjs/marked`, MIT, with no dependencies; it ships its own types
  (`lib/marked.d.ts`) and an ES module.
- 18.2.1 is the newest, but it came out on 2026-11-16, two days ago. 18.1.3 (2026-11-02) is the
  newest release at least two weeks old, a guard against a bad or hijacked fresh release.

## What renders, and what stays plain

- **Rendered** (text written to be read):
  - replies, stored and streaming;
  - agent briefs and reports (the body under the sender's heading);
  - wiki pages, the manual's included.
- **Plain** (text shown exactly):
  - your own messages: what you typed is what you see;
  - thinking;
  - tool calls and results;
  - the context rows: the system prompt, context changes and compaction summaries, which show
    what the model was told;
  - a wiki page's past revisions, which are there for comparing.

## Interfaces

### `apps/web/app/markdown.ts` (new, pure, no React)

```ts
/** An absolute `https:`, `http:` or `mailto:` URL, as `safeUrl` checked it. */
export type SafeUrl = string & { readonly __safe: unique symbol };

export type Align = "left" | "center" | "right" | null;

/** Text inside a block. A link's target is always a SafeUrl; there is no image or HTML node. */
export type Inline =
  | { kind: "text"; text: string }
  | { kind: "strong" | "em" | "del"; children: Inline[] }
  | { kind: "code"; text: string }
  | { kind: "link"; href: SafeUrl; children: Inline[] }
  | { kind: "break" };

export type Block =
  | { kind: "paragraph"; children: Inline[] }
  | { kind: "heading"; level: 1 | 2 | 3 | 4 | 5 | 6; children: Inline[] }
  | { kind: "code"; lang: string | null; text: string }
  | { kind: "quote"; children: Block[] }
  | { kind: "list"; ordered: boolean; start: number; loose: boolean; items: ListItem[] }
  | { kind: "table"; align: Align[]; header: Inline[][]; rows: Inline[][][] }
  | { kind: "rule" };

/** `checked` is null for an item that isn't a task. */
export interface ListItem {
  checked: boolean | null;
  children: Block[];
}

/**
 * `text` (model or wiki text, untrusted) as blocks. Never throws: any input, including a
 * half-streamed reply, gives blocks. Single newlines are line breaks.
 * - Raw HTML, and any token type the parser doesn't know, stay text, exactly as written.
 * - An image becomes a link to it, its alt text as the label, when its URL is safe, and text
 *   otherwise: nothing is ever loaded.
 * - A link whose URL isn't safe becomes its text.
 */
export function parseMarkdown(text: string): Block[];

/**
 * `href` when it parses as an absolute URL with protocol `https:`, `http:` or `mailto:`, else null.
 * Relative (`/chat/3`), protocol-relative (`//x`), `javascript:`, `data:`, `vbscript:` and
 * anything unparsable are all null.
 */
export function safeUrl(href: string): SafeUrl | null;
```

- **Why a tree of our own,** not marked's tokens straight into JSX: it parses the untrusted text
  into precise types once, at the edge. The view then can't forget a case.
  - Its switch over `Block["kind"]` and `Inline["kind"]` has no default arm, so a new kind fails
    to compile.
  - It can only write an `href` that is a `SafeUrl`.
- **Why `.ts`:** Node's type stripping runs it, so `check-markdown.mjs` tests it the way the
  other `check-*.mjs` scripts test their modules.

### `apps/web/app/markdown-view.tsx` (new)

```tsx
/**
 * `text` rendered as markdown (`parseMarkdown`): never as HTML. Memoized on `text`, so a stored
 * reply doesn't re-parse while another streams. Links open in a new tab, with `noopener
 * noreferrer`, and show their URL on hover.
 */
export const Markdown = memo(function Markdown({ text }: { text: string }): ReactNode { ... });
```

What each block looks like:
- **Headings:** a reply's `#` renders as `<h3>`, down to `<h6>`, so the page's own headings stay
  above it (the wiki's page title is an `<h2>`). They're bold, from 1.15rem down to the body
  size.
- **Code blocks:** in a bordered `surface-2` box that scrolls sideways rather than wrapping. Its
  language and a Copy button sit on its top line.
- **Tables:** inside a box that scrolls sideways at narrow widths.
- **Task items:** a disabled checkbox.
- **Quotes:** a left rule in `line-strong`.

### `apps/web/app/copy.tsx` (moved, unchanged)

`useCopy`, `CopyButton`, `CopyFace` and `COPY_LABEL` move out of `conversation.tsx`, so code
blocks in the wiki can use the same button without loading the conversation's module.

### Where it's used

- `EntryView` and `LiveReply`: `<div className="text">{text}</div>` becomes
  `<div className="text md"><Markdown text={text} /></div>`.
- `AgentMessage`: the body.
- `wiki.tsx`: the current page. The revisions stay `<pre>`.
- `app.css`: an `.md` block resets `white-space` to normal (code blocks keep `pre`), and spaces
  the blocks.

## Tests

`apps/web/scripts/check-markdown.mjs` runs as `check:markdown`, added to the root `pnpm check`
beside the other web checks. It's sized like `check-folder-picker.mjs`, and every case asserts on
the tree `parseMarkdown` returns:

1. **Each construct:**
   - headings 1 to 6;
   - paragraphs, and a single newline as a break;
   - strong, em, strikethrough and inline code;
   - a fenced block with and without a language, and an indented block;
   - quotes, ordered lists with a start, tight and loose lists, and checked and unchecked tasks;
   - a table with each alignment;
   - a rule, a bare URL, and a reference-style link.
2. **Unsafe links become text:**
   - `javascript:` in any case and with leading spaces;
   - `data:`, `vbscript:`, a relative path, `//host`, and an empty target;
   - the same as an image, and as `<a href>` HTML.
   - `https:`, `http:` and `mailto:` are linked.
3. **HTML is text:** `<script>…</script>`, `<img src=x onerror=…>` and `<b>x</b>` come back as
   text, exactly as written.
4. **Text as written:** `AT&T`, `a < b > c`, `snake_case_name`, and a non-ASCII line.
   - If marked's tokens carry `&amp;`-style escapes, the parser undoes exactly the five
     characters marked escapes. I'll find out in step 2, from the installed source.
5. **Never throws, never links unsafely** (a property, with a fixed seed):
   - 5,000 random strings over a markdown-heavy alphabet (`*_` backticks `[]()<>!#|-:\` space,
     newline, letters, `javascript:`);
   - plus every prefix of a long sample reply, as streaming shows it.
   - For each, the parse returns, and a walk finds every link's `href` matching
     `^(https?|mailto):` and every node kind in the closed set.

Each check goes red when its code is broken, and I watch that happen before it passes. For
example, letting `safeUrl` return every `href` fails case 2, and dropping the HTML-as-text branch
fails case 3.

No new Rust tests: the server doesn't change.

## End-to-end check (free: a fake model, no paid calls)

1. **The setup:** a QA daemon on port 7787, on a database copy, with the fake Ollama from the
   robust-tools e2e. It's scripted to stream one reply holding every construct above, plus the
   hostile cases from tests 2 and 3, then a second reply in the same chat.
2. **In the built-in browser,** with a script on the page:
   - no `<img>` and no `a[href^="javascript"]` anywhere in the transcript;
   - the expected counts of `h3`, `table`, `pre`, `li` and checkboxes;
   - `<script>` shows as text;
   - each link has `target="_blank"` and `rel="noopener noreferrer"`;
   - the reply's Copy copies the raw markdown, and a code block's Copy copies its code;
   - the console shows no errors and no CSP reports.
3. **Streaming:** the reply forms while it streams, and an open code fence shows as code until it
   closes. The stored reply above it doesn't re-render: I check that with a mark in the
   component.
4. **An agent's report** in a parent chat, and a manual page in the wiki, both render.
5. **Screenshots:** desktop and 375 px wide, light and dark, of the reply, a wide table and a
   long code line.
6. **Speed:** the time to parse and render a 5 KB and a 50 KB reply, at each 40 ms batch of a
   scripted stream, as p50 and p99 in the browser.
   - Pass: a p99 under 8 ms at 50 KB.
   - If it fails: parse only the changed tail, by splitting at block boundaries and memoizing
     the finished blocks.
7. **Bundle size:** the gzip size of the JS before and after. I estimate about +13 KB for marked,
   which I'll confirm with the build. The last local build's JS was about 188 KB gzipped.

## Steps

Each step leaves `pnpm check` green and is one commit.

1. **Structural:** move the copy button and its hook into `copy.tsx`, unchanged. The checks pass
   as they are.
2. **The parser:** add `marked` 18.1.3, `markdown.ts`, `check-markdown.mjs` and `check:markdown`.
   Nothing on screen changes.
3. **Replies:** `markdown-view.tsx`, the `.md` styles, and `EntryView` and `LiveReply` using it.
   Update the reply lines in `docs/ARCHITECTURE.md`.
4. **Agent briefs and reports.**
5. **Wiki pages:** the current page renders, and revisions stay plain. Update the comments at
   `wiki.tsx:12-17` and `app.css:555`, and `docs/ARCHITECTURE.md:333-334`.
6. **The end-to-end check, the speed and the bundle size,** recorded in this plan's Progress.

Pushing and deploying each wait for your go-ahead, as always.

## Risks

- **Unsafe output.** Model text is untrusted, and so is a wiki page an agent wrote under prompt
  injection. Four layers guard it:
  - the closed tree, with no image or HTML node;
  - `SafeUrl` on every link;
  - React escaping all text;
  - the CSP as the last wall.
  - Tests 2, 3 and 5 pin it, and the e2e checks the page.
- **A misleading link.** A link's text can differ from its target. The URL shows on hover, and
  the link opens in a new tab with no referrer (the page already sends `no-referrer`).
- **Markdown eats characters.** A model's literal `2*3*4` or `**` can turn into emphasis.
  - This is standard markdown behavior, and every other chat UI does the same.
  - The reply's Copy still gives the raw text.
- **A changed look while streaming.**
  - An unclosed `**` shows as written until it closes.
  - A table shows as a paragraph until its second line arrives.
  - Both last one 40 ms batch or so.
- **Speed on long chats** is guarded by the memo; check 6 measures the long-reply case.
- **Supply chain:** one new package, pinned exactly, with no dependencies, at a release more than
  two weeks old.

## Rollback and what you'll see

- **What you'll see:**
  - Replies, reports and wiki pages show formatting.
  - Single newlines still break lines, as they do today.
  - Links open in a new tab.
  - Images show as links instead of loading.
  - HTML still shows as text.
- **What changes in the build:**
  - one new dependency, with a `pnpm-lock.yaml` change;
  - a new `check:markdown` in `pnpm check`;
  - a bigger JS bundle (step 6 measures it).
- **Rollback:** revert the commits. Nothing is stored or migrated, so a deploy rolls back the
  usual way (the previous release's symlink).

## Open questions (my pick first)

1. **Single newlines.**
   - *Pick:* a line break (`breaks: true`), as today's plain text shows them, and as GitHub
     comments do.
   - *Else:* CommonMark's rule, where a single newline joins the lines into one paragraph.
2. **What renders.**
   - *Pick:* replies, agent briefs and reports, and wiki pages.
   - *Else:* thinking and compaction summaries too.
3. **Links inside Director** (`/chat/12`, `/wiki?…`).
   - *Pick:* shown as text in this plan.
   - *Else:* allow same-site paths, opening in the same tab.
4. **Code highlighting.**
   - *Pick:* none in this plan: it needs its own dependency and theme colors, so it's a
     follow-up.
   - *Else:* add one now.

## Follow-ups (not in this plan)

- Code highlighting.
- Math (`$…$`) and diagrams (Mermaid): no real reply has used them yet.
- Rendering in the message rail's summaries.
- A lint or check that fails on any `dangerouslySetInnerHTML` or `innerHTML` in `apps/web`, to
  keep the "never HTML from a string" rule true.

## Progress

All on `direct-providers`, pushed and deployed (the last part of this section).

1. **b00a1fc**: the copy button moves to `copy.tsx`, unchanged. Its `CopyFace` draws with the
   conversation's `Icon`, so `Icon` moves too, into `icon.tsx`. The removed and added lines match
   apart from `export` and imports.
2. **10512d1**: `marked` 18.1.3 (exact pin, integrity in the lockfile), `markdown.ts`,
   `check-markdown.mjs` as `check:markdown` in `pnpm check`.
   - What a probe of the lexer found, which the parser handles:
     - Text comes back as written (`AT&T`, `a < b`): no unescaping needed.
     - Raw HTML comes as `html` tokens, images as `image`, `javascript:` links as plain `link`.
     - A loose task item's checkbox is inside its paragraph.
     - An empty label has no tokens, so the link shows its URL.
     - A link can hold an image.
     - `&amp;` stays as written in text and URLs, as in plain text; marked decodes numeric
       references only. Noted in `parseMarkdown`'s comment.
   - Watched failing: `safeUrl` allowing any scheme fails 3 checks, the random-input one
     included; dropping inline HTML fails the raw-HTML check.
3. **798a4a9**: replies, stored and streaming. A `:is()` reset outranked the heading spacing (it
   takes its most specific argument's weight); fixed with `:where()` before the commit.
4. **ee73c9d**: briefs and reports.
5. **0a2e5f8**: wiki pages; a past revision stays a `<pre>` as written.
6. **b08b6b8**: the speed check failed at first, so the fallback went in (below).

**The end-to-end check** ran on a QA daemon on 7787 (fresh data dir), `fake-md.mjs` streaming as
Ollama, in the built-in browser, signed up from the page with a password made there and never
shown. Scratch scripts: `fake-md.mjs`, `qa-md.mjs`, `md-long.mjs`, `bench-entry.js`,
`build-bench.mjs`.
- The sample reply (every construct, plus `javascript:` and relative links, `<script>`,
  `<img onerror>` in a table cell, a raw `<div>` block):
  - no `<img>` and no `a[href^=javascript]` on the page;
  - h3 1, h4 1, h6 1, table 1, pre 1, li 7, checkboxes 2 (1 checked), hr 1;
  - the `<script>` line, the cell and the `<div>` block show as text;
  - all 3 links have `target=_blank`, `rel="noopener noreferrer"` and the URL as title.
- The reply's Copy gives the raw markdown, and a code block's Copy its code.
- No CSP refusals and no React messages in the console. Its only errors are the events stream cut
  by the QA daemon's restarts, and two API probes of mine.
- Streaming: the reply formats as it arrives, and an open fence showed as code in 38 of 274
  samples taken during a stream.
  - A temporary `performance.mark` in `Markdown`, built and then removed, counted renders while a
    5 KB reply streamed. The four stored replies above it rendered 0 times. The streaming one
    rendered 29 times, and the new stored one once.
- A hire: the brief (list, code block) renders in the worker's chat, and the report (heading,
  bold, table) in the parent's.
- The wiki: a two-revision page renders, with its `<script>` and `javascript:` image as text, and
  revision 1 shows as written. The manual's `director/tools` shows no raw `**` or `#`.
- Screenshots at desktop and 375 px, light and dark. At 375 px the page doesn't scroll sideways,
  and the long code line scrolls in its box.

**Speed.** This is the real `Markdown` in React's production build, in the page. Each prefix a
stream shows is rendered at 48 characters per 40 ms batch (a fast model), and parse, render,
commit and a forced layout are timed per batch.

| | p50 | p99 | Pass (p99 < 8 ms) |
|---|---|---|---|
| 5 KB, 116 batches, before and after the memo | 1.0, 0.9 ms | 2.4, 2.2 ms | yes |
| 50 KB, 1,071 batches, every block rendering | 3.8 to 4.1 ms | 9.6 to 11.4 ms | no |
| 50 KB, finished blocks memoized (b08b6b8) | 3.4 to 3.5 ms | 7.3 to 7.7 ms | yes, narrowly |

- Parsing alone takes a p99 of 3.3 to 4.3 ms at 50 KB. Most of the failing time was React
  re-rendering all 545 blocks.
- **The fallback taken:** only its render-side half. Each top-level block is memoized on its
  tree (`sameBlock`), and the whole text is still parsed at each batch. So whole-text rules, such
  as a reference link defined further down or a list's looseness, stay exact.
- Parsing only the tail is left until it's measured to matter.

**Bundle:** JavaScript went from 184.6 KB to 200.5 KB gzipped, +15.9 KB against the 13 KB
estimate (brotli: 163.0 KB to 177.5 KB). `marked` and the view are in their own chunk
(`markdown-view-*.js`, 16.4 KB gzipped), which loads with the chat and wiki pages.

**Found while building, left alone:**
- The manual's pages are hard-wrapped at about 100 columns. With single newlines as breaks
  (pick 1), they show ragged lines on a narrow column, as they did as plain text. Two fixes: join
  the manual's paragraphs in its source, or use CommonMark's joining for wiki pages only.
- At 375 px, a table with one long cell squeezes another column to about a word per line, since
  the browser fits the table rather than scrolling it.
- The message rail and the tool rows still show the raw text (the rail was a follow-up already).

**Push and deploy, 2026-11-18, each with your go-ahead.**
- **Push:** `efa600a..d1063a4` to `origin/direct-providers`, a fast-forward, with this plan's own
  commit `3791138`.
- **Deploy:** `d1063a4` went to director.subash.us at 16:27:24 UTC as
  `director-0.1.0-d1063a41fc` (21.9 MB), by `release-linux.ps1` and `upgrade.sh`. Only the web app
  changed since the last deploy: no server, schema or `deploy/` change. The tarball holds
  `markdown-view-C2AZqi9U.js`, and the box serves it at the same 55,619 bytes.
- **Before:** the box was quiet: no turns or streams, one machine linked, load 0.09, schema 49
  with `quick_check` ok.
- **After, the box:**
  - 0 restarts and no warnings or errors. Machine 3 (fedora) relinked a second after the start.
  - Schema 49, with `quick_check` ok on the live database and on the snapshot
    `pre-upgrade-20261118T162724Z.db`, no broken foreign key, and all 8 chats there.
- **After, the public side:**
  - 119 of 120 tries of the public `/api/health` (16:27:17 to 16:31:11) answered 200. The other
    one, at 16:27:24.372, got a 502. The journal has the old daemon stopped at 16:27:24.239 and
    the new one listening at 24.353, and `director-bridge` (`systemd-socket-proxyd`) fails a
    connection that comes while nothing listens. That's the gap `plans/managed-deployment.md`'s
    restore drill measured (0.17 s, "likely a 502", not seen then), seen for the first time.
  - The page and its 10 scripts and styles answer 200. The other sites answered 200, 307, 404,
    200 and 307 at their roots (subash.us, app, api, docs, pandecta), as at the last deploy.
- **After, in your signed-in Chrome, read-only** (counts taken in the page, no text read out):
  - All 8 chats render: 27 markdown bodies with 72 paragraphs, 9 lists, 43 bold and 25 inline
    code spans, no raw `**` or backticks left, and no image.
  - All 8 wiki pages render, with 18 headings and 15 lists, and no raw `#`.
  - No console errors on `/chat`, the chats or `/wiki`.
- **Found, left alone:** `/chats` (my typo for `/chat`) gets the page from the server, then the
  client router's "404 Not Found", with React error #418 (a hydration mismatch) in the console.
  This change doesn't touch the router or that page; whether the last build did the same wasn't
  checked.
- **Rollback:** point `current` at `director-0.1.0-007b799b4d` and restart `directord`. The schema
  didn't change, so the snapshot needn't go back.

**The three found and left alone, fixed 2026-11-19** (on `direct-providers`, deployed with your
go-ahead; below). Each was checked in the browser pane on a fresh QA daemon, before and after:
- **`/chats`** (`87368b3`): the router's own 404 had no loader to wait for, so the first render
  was the error page, not the prerendered "Loading…". A catch-all route inside the shell waits on
  the shell's loader like every page. Before: #418 in the console. After: none, and "Not found"
  in the shell with a link to a new chat. `/chat` had no error before either, and `/wiki` is
  still its own page.
- **The 375 px table** (`5120be1`): the sample's table fitted its 317 px box with every column at
  its longest word, so the long cell took 10 lines. Each body cell now keeps a minimum width of
  its longest line, up to 20 characters. That table is 465 px, scrolling in its box, with the
  long cell on 3 lines; at 1280 px it is the same within 2 px.
- **The manual's hard wraps** (`ae0a5c7`): its paragraphs and list items are joined, one to a
  line, by a scratch script that checked itself. Under CommonMark, as GitHub shows the files, the
  HTML is the same as before. The app's parser finds no break left; there were 155 across the
  eight pages. `the_manual_keeps_each_paragraph_on_one_line` fails on a line that continues the
  one above it.
- **Deployed** 2026-11-19 01:58:23 UTC as `director-0.1.0-56e307b441` (21.9 MB, `upgrade.sh`),
  with the flaky test fix and these records (`d1328d6..56e307b`, pushed first).
  - **Before:** quiet. No turns or streams, machines 2 and 3 linked, schema 49, and no warning in
    the last 10 minutes.
  - **The restart:** "shutting down" at .832, and the new daemon listening at 24.064 with
    `socket="passed by systemd"`: 232 ms. Machines 3 and 2 relinked 1.6 s later. The daemon
    logged no warning, and the bridge no error.
  - Schema 49, with `quick_check` ok on the live database and on the snapshot
    `pre-upgrade-20261119T015823Z.db`, which has no broken foreign key.
  - **The public poll** from TOWER, 4 loops of fresh connections from 01:58:15 to 02:00:45:
    1,059 of 1,059 answered 200, the 6 started across the restart in at most 0.65 s.
  - **Live, in your Chrome** (element counts only): `/chats` shows the Not found page in the
    shell, with no console error after a reload. The eight manual pages show no `<br>`.
  - The page, its 10 scripts and styles, `/chats`, `/agents` and `/settings` answered 200. The
    other sites answered 200, 307, 404, 200 and 307 at their roots, as before.
  - `upgrade.sh` kept three releases, so `director-0.1.0-d1063a41fc` is gone from the box.
  - **Rollback:** point `current` at `director-0.1.0-0f527c75b6` and restart `directord`. The
    schema didn't change, so the snapshot needn't go back.

## Checked for this plan

- **Read:** `~/.agents/ENGINEERING.md` Design, Tests, Performance and numerics, and Security.
- **Read:**
  - the code above;
  - marked 18.1.3's type definitions (`lib/marked.d.ts`, from unpkg);
  - the registry's release dates and dependencies for marked, markdown-it, micromark,
    react-markdown and dompurify.
- **Run:** the reply stats on the box's nightly snapshot on TOWER (a scratch SQL file, read-only,
  counting only).
- **Not run:** nothing has been installed or built. The speed and bundle figures are estimates
  until steps 2 and 6.
