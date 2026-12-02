// Markdown in text written to be read (replies, agents' briefs and reports, wiki pages), parsed
// into a closed tree that markdown-view.tsx turns into elements. Nothing here makes HTML: raw HTML
// stays text, an image becomes a link to it, and a link's target is always a SafeUrl. marked's
// lexer does the parsing; its tokens are untrusted shapes until toBlock and toInlines have read
// them. Plain .ts, so scripts/check-markdown.mjs runs it under Node.
import { lexer, type MarkedToken, type Token } from "marked";

declare const checked: unique symbol;
/** An absolute `https:`, `http:` or `mailto:` URL, as `safeUrl` checked it. */
export type SafeUrl = string & { readonly [checked]: true };

export type Align = "left" | "center" | "right" | null;

/**
 * Text inside a block. A link's target is always a SafeUrl; there is no image or HTML node. A wiki
 * link names a page of the wiki the text is in, by a path `wikiPath` checked.
 */
export type Inline =
  | { kind: "text"; text: string }
  | { kind: "strong" | "em" | "del"; children: Inline[] }
  | { kind: "code"; text: string }
  | { kind: "link"; href: SafeUrl; children: Inline[] }
  | { kind: "wikilink"; path: string; children: Inline[] }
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
 * `text` (model or wiki text, untrusted) as blocks. Any input, a half-streamed reply included,
 * gives blocks; marked throws only from its own infinite-loop guard, which check-markdown.mjs's
 * random inputs look for. Single newlines are line breaks.
 * - Raw HTML, and any token type the parser doesn't know, stay text, exactly as written.
 * - An image becomes a link to it, its alt text as the label, when its URL is safe, and text
 *   otherwise: nothing is ever loaded.
 * - A link whose URL isn't safe becomes its text.
 * - Character references show as written (`&amp;` stays `&amp;`), as in plain text; marked
 *   itself turns numeric ones (`&#65;`) into their characters.
 */
export function parseMarkdown(text: string, options: { wikiLinks?: boolean } = {}): Block[] {
  // A new options object each time: the lexer stores its tokenizer on the one it's given.
  const parsed = blocks(lexer(text, { gfm: true, breaks: true }));
  return options.wikiLinks ? parsed.map(linkBlock) : parsed;
}

/**
 * A wiki link, as the server reads one (`wiki/links.rs`): `[[path]]`, or `[[path|label]]` to show
 * the label. Its path holds no bracket, `|` or line break; its label no bracket or line break.
 */
const WIKI_LINK = /\[\[([^[\]\n|]+)(?:\|([^[\]\n]*))?\]\]/g;

/** Longest path a page can have, in characters (`wiki.rs`'s `MAX_PATH_CHARS`). */
const MAX_PATH_CHARS = 200;

/**
 * `path` trimmed, when it can name a page, as the server's `check_path` decides: lowercase
 * letters, digits, `.`, `_` and `-`, in segments joined by `/`, none empty, `.` or `..`.
 */
export function wikiPath(path: string): string | null {
  const trimmed = path.trim();
  if (trimmed === "" || [...trimmed].length > MAX_PATH_CHARS) return null;
  const segments = trimmed.split("/");
  const ok = segments.every((segment) => /^[a-z0-9._-]+$/.test(segment) && segment !== "." && segment !== "..");
  return ok ? trimmed : null;
}

/** `block` with the wiki links in its text: never in code, and never inside a link's label. */
function linkBlock(block: Block): Block {
  switch (block.kind) {
    case "paragraph":
    case "heading":
      return { ...block, children: linkInlines(block.children) };
    case "quote":
      return { ...block, children: block.children.map(linkBlock) };
    case "list":
      return { ...block, items: block.items.map((item) => ({ ...item, children: item.children.map(linkBlock) })) };
    case "table":
      return {
        ...block,
        header: block.header.map(linkInlines),
        rows: block.rows.map((row) => row.map(linkInlines)),
      };
    case "code":
    case "rule":
      return block;
  }
}

function linkInlines(inlines: Inline[]): Inline[] {
  return inlines.flatMap((inline): Inline[] => {
    if (inline.kind === "text") return linkText(inline.text);
    if (inline.kind === "strong" || inline.kind === "em" || inline.kind === "del") {
      return [{ ...inline, children: linkInlines(inline.children) }];
    }
    // Code shows as written, and a link can't hold a link.
    return [inline];
  });
}

/** `text` split at its wiki links; one whose path can't name a page stays text. */
function linkText(text: string): Inline[] {
  const out: Inline[] = [];
  let from = 0;
  for (const match of text.matchAll(WIKI_LINK)) {
    const path = wikiPath(match[1] ?? "");
    if (path === null) continue;
    if (match.index > from) out.push({ kind: "text", text: text.slice(from, match.index) });
    const label = match[2] === undefined ? path : match[2];
    out.push({ kind: "wikilink", path, children: [{ kind: "text", text: label === "" ? path : label }] });
    from = match.index + match[0].length;
  }
  if (from < text.length) out.push({ kind: "text", text: text.slice(from) });
  return out;
}

/**
 * Whether two blocks from parseMarkdown are the same. While a reply streams, every block but the
 * last comes out the same each time, and the view skips rendering those.
 */
export function sameBlock(a: Block, b: Block): boolean {
  return same(a, b);
}

/** The trees are plain data (strings, numbers, booleans, null, arrays, plain objects), so a walk decides it. */
function same(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (Array.isArray(a) || Array.isArray(b)) {
    return (
      Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((item, index) => same(item, b[index]))
    );
  }
  if (!isRecord(a) || !isRecord(b)) return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => Object.hasOwn(b, key) && same(a[key], b[key]));
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

const SAFE_PROTOCOLS = new Set(["https:", "http:", "mailto:"]);

/**
 * `href` when it parses as an absolute URL with protocol `https:`, `http:` or `mailto:`, else null.
 * Relative (`/chat/3`), protocol-relative (`//x`), `javascript:`, `data:`, `vbscript:` and
 * anything unparsable are all null. The URL comes back as the parser normalized it, so the link
 * goes where the check looked.
 */
export function safeUrl(href: string): SafeUrl | null {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    // The URL constructor's only answer for "not an absolute URL" (URL.canParse is newer than
    // the browsers the build targets).
    return null;
  }
  return SAFE_PROTOCOLS.has(url.protocol) ? (url.href as SafeUrl) : null;
}

/**
 * Every token type marked's own tokenizers make. The lexer's `Token` also admits extension
 * tokens (`Tokens.Generic`, any `type`, any fields); none are registered, and a token of any type
 * not listed here shows as its raw text. The Record must name every MarkedToken type, so a marked
 * upgrade that adds one fails to compile here.
 */
const KNOWN: Record<MarkedToken["type"], true> = {
  blockquote: true,
  br: true,
  checkbox: true,
  code: true,
  codespan: true,
  def: true,
  del: true,
  em: true,
  escape: true,
  heading: true,
  hr: true,
  html: true,
  image: true,
  link: true,
  list: true,
  list_item: true,
  paragraph: true,
  space: true,
  strong: true,
  table: true,
  text: true,
};

function isKnown(token: Token): token is MarkedToken {
  return Object.hasOwn(KNOWN, token.type);
}

function blocks(tokens: Token[]): Block[] {
  const out: Block[] = [];
  for (const token of tokens) {
    const block = toBlock(token);
    if (block !== null) out.push(block);
  }
  return out;
}

/** A block token as a block; null for those that show nothing (blank lines, link definitions). */
function toBlock(token: Token): Block | null {
  if (!isKnown(token)) return rawParagraph(token.raw);
  switch (token.type) {
    case "space":
    case "def":
    // A tight task item's box, before its text; ListItem.checked carries it.
    case "checkbox":
      return null;
    case "paragraph":
      return { kind: "paragraph", children: inlines(token.tokens) };
    // A tight list item's text.
    case "text":
      return token.tokens === undefined
        ? rawParagraph(token.text)
        : { kind: "paragraph", children: inlines(token.tokens) };
    case "heading":
      return { kind: "heading", level: headingLevel(token.depth), children: inlines(token.tokens) };
    case "code":
      return { kind: "code", lang: token.lang?.trim() || null, text: token.text };
    case "blockquote":
      return { kind: "quote", children: blocks(token.tokens) };
    case "list":
      return {
        kind: "list",
        ordered: token.ordered,
        start: token.start === "" ? 1 : token.start,
        loose: token.loose,
        items: token.items.map((item) => ({
          checked: item.task ? (item.checked ?? false) : null,
          children: blocks(item.tokens),
        })),
      };
    case "table":
      return {
        kind: "table",
        align: token.align,
        header: token.header.map((cell) => inlines(cell.tokens)),
        rows: token.rows.map((row) => row.map((cell) => inlines(cell.tokens))),
      };
    case "hr":
      return { kind: "rule" };
    // Raw HTML is shown, never made.
    case "html":
      return rawParagraph(token.text);
    // Only ever inside a list, which reads its items itself.
    case "list_item":
      return rawParagraph(token.raw);
    // Inline tokens come inside a block's tokens; one at the top level still shows.
    case "br":
    case "codespan":
    case "del":
    case "em":
    case "escape":
    case "image":
    case "link":
    case "strong":
      return { kind: "paragraph", children: inlines([token]) };
  }
}

/** Inline tokens as inlines, with adjacent text joined. `inLink`: inside a link's label. */
function inlines(tokens: Token[], inLink = false): Inline[] {
  const out: Inline[] = [];
  for (const token of tokens) {
    for (const inline of toInlines(token, inLink)) {
      const last = out.at(-1);
      if (inline.kind !== "text") out.push(inline);
      else if (inline.text === "") continue;
      else if (last?.kind === "text") last.text += inline.text;
      else out.push({ kind: "text", text: inline.text });
    }
  }
  return out;
}

function toInlines(token: Token, inLink: boolean): Inline[] {
  if (!isKnown(token)) return [{ kind: "text", text: token.raw }];
  switch (token.type) {
    case "text":
      return token.tokens === undefined ? [{ kind: "text", text: token.text }] : inlines(token.tokens, inLink);
    case "escape":
      return [{ kind: "text", text: token.text }];
    case "strong":
    case "em":
    case "del":
      return [{ kind: token.type, children: inlines(token.tokens, inLink) }];
    case "codespan":
      return [{ kind: "code", text: token.text }];
    case "br":
      return [{ kind: "break" }];
    // A link can't hold a link, so inside one, a link or an image shows its label only.
    case "link":
    case "image": {
      const label = inlines(token.tokens, true);
      const href = inLink ? null : safeUrl(token.href);
      if (href === null) return label;
      return [{ kind: "link", href, children: label.length > 0 ? label : [{ kind: "text", text: href }] }];
    }
    // Raw HTML is shown, never made.
    case "html":
      return [{ kind: "text", text: token.text }];
    // A loose task item's box, inside its paragraph; ListItem.checked carries it.
    case "checkbox":
    case "space":
    case "def":
      return [];
    // Block tokens come only at block level; one inside a block still shows.
    case "paragraph":
    case "heading":
    case "code":
    case "blockquote":
    case "list":
    case "list_item":
    case "table":
    case "hr":
      return [{ kind: "text", text: token.raw }];
  }
}

/** Text shown as written, its newlines as line breaks. */
function rawParagraph(text: string): Block {
  const children: Inline[] = [];
  for (const [index, line] of text.replace(/\n+$/, "").split("\n").entries()) {
    if (index > 0) children.push({ kind: "break" });
    if (line !== "") children.push({ kind: "text", text: line });
  }
  return { kind: "paragraph", children };
}

function headingLevel(depth: number): 1 | 2 | 3 | 4 | 5 | 6 {
  switch (depth) {
    case 1:
    case 2:
    case 3:
    case 4:
    case 5:
      return depth;
    default:
      return 6;
  }
}
