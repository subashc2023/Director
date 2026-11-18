# Markdown in replies and the wiki

Status: **draft 2026-11-18, waiting for your approval.** Nothing is built.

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
