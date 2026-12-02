// Tests for what parseMarkdown makes of markdown (app/markdown.ts), above all of untrusted
// markdown: every construct, unsafe links and raw HTML kept as text, and random input.
import assert from "node:assert/strict";
import { test } from "vitest";
import { parseMarkdown, safeUrl, sameBlock, wikiPath } from "../app/markdown.ts";

const text = (value) => ({ kind: "text", text: value });
const paragraph = (...children) => ({ kind: "paragraph", children });
const link = (href, ...children) => ({ kind: "link", href, children });
const item = (checked, ...children) => ({ checked, children });
const lineBreak = { kind: "break" };

const BLOCK_KINDS = new Set(["paragraph", "heading", "code", "quote", "list", "table", "rule"]);
const INLINE_KINDS = new Set(["text", "strong", "em", "del", "code", "link", "break"]);

/** Every node of `blocks`, checked against the closed set; returns every link's href. */
function walk(blocks) {
  const hrefs = [];
  const inline = (node) => {
    assert.ok(INLINE_KINDS.has(node.kind), `inline kind ${node.kind}`);
    if (node.kind === "link") hrefs.push(node.href);
    if ("children" in node) node.children.forEach(inline);
  };
  const block = (node) => {
    assert.ok(BLOCK_KINDS.has(node.kind), `block kind ${node.kind}`);
    if (node.kind === "quote") node.children.forEach(block);
    else if (node.kind === "list") for (const entry of node.items) entry.children.forEach(block);
    else if (node.kind === "table") [node.header, ...node.rows].flat(2).forEach(inline);
    else if ("children" in node) node.children.forEach(inline);
  };
  blocks.forEach(block);
  return hrefs;
}

/** A reply using everything, the hostile cases included, for the streaming check. */
const SAMPLE = [
  "# Plan",
  "Some **bold**, *em*, ~~gone~~ and `code` text,",
  "on two lines. See https://example.com/docs?a=1&b=2 or [the guide](https://example.com/guide).",
  "",
  "## Steps",
  "1. First",
  "2. Second, with a [bad link](javascript:alert(1))",
  "   - nested *item*",
  "",
  "- [x] done",
  "- [ ] todo",
  "",
  "> A quote",
  "> over two lines",
  "",
  "```rust",
  'fn main() { println!("<b>hi</b> & bye"); }',
  "```",
  "",
  "| Name | Count | Note |",
  "|:-----|------:|:----:|",
  "| a | 1 | <img src=x onerror=alert(1)> |",
  "| b | 22 | ![pic](https://example.com/p.png) |",
  "",
  "---",
  "",
  "<script>alert(1)</script> and <b>bold?</b> AT&T a < b",
  "",
  "<div>",
  "raw block",
  "</div>",
].join("\n");

const tests = {
  "headings 1 to 6"() {
    const blocks = parseMarkdown("# a\n## b\n### c\n#### d\n##### e\n###### f");
    assert.deepEqual(
      blocks.map((block) => [block.kind, block.level]),
      [1, 2, 3, 4, 5, 6].map((level) => ["heading", level]),
    );
    assert.deepEqual(blocks[0].children, [text("a")]);
  },

  "paragraphs, and a single newline as a line break"() {
    assert.deepEqual(parseMarkdown("one\ntwo\n\nthree"), [
      paragraph(text("one"), lineBreak, text("two")),
      paragraph(text("three")),
    ]);
  },

  "strong, em, strikethrough and inline code"() {
    assert.deepEqual(parseMarkdown("**b** *i* ~~s~~ `c < d`"), [
      paragraph(
        { kind: "strong", children: [text("b")] },
        text(" "),
        { kind: "em", children: [text("i")] },
        text(" "),
        { kind: "del", children: [text("s")] },
        text(" "),
        { kind: "code", text: "c < d" },
      ),
    ]);
  },

  "code blocks: fenced with and without a language, and indented"() {
    assert.deepEqual(parseMarkdown("```js\nif (a < b && c) {}\n```"), [
      { kind: "code", lang: "js", text: "if (a < b && c) {}" },
    ]);
    assert.deepEqual(parseMarkdown("```\nx\n```"), [{ kind: "code", lang: null, text: "x" }]);
    assert.deepEqual(parseMarkdown("    indented"), [{ kind: "code", lang: null, text: "indented" }]);
  },

  quotes() {
    assert.deepEqual(parseMarkdown("> q\n> r"), [
      { kind: "quote", children: [paragraph(text("q"), lineBreak, text("r"))] },
    ]);
  },

  "lists: ordered with a start, tight and loose"() {
    assert.deepEqual(parseMarkdown("3. a\n4. b"), [
      {
        kind: "list",
        ordered: true,
        start: 3,
        loose: false,
        items: [item(null, paragraph(text("a"))), item(null, paragraph(text("b")))],
      },
    ]);
    const [loose] = parseMarkdown("- a\n\n- b");
    assert.equal(loose.ordered, false);
    assert.equal(loose.start, 1);
    assert.equal(loose.loose, true);
  },

  "task items, tight and loose, without their [ ] in the text"() {
    for (const source of ["- [ ] a\n- [x] b", "- [ ] a\n\n- [x] b"]) {
      const [list] = parseMarkdown(source);
      assert.deepEqual(list.items, [item(false, paragraph(text("a"))), item(true, paragraph(text("b")))], source);
    }
  },

  "a table with each alignment"() {
    assert.deepEqual(parseMarkdown("| a | b | c | d |\n|:--|:-:|--:|---|\n| 1 | **2** | `3` | 4 |"), [
      {
        kind: "table",
        align: ["left", "center", "right", null],
        header: [[text("a")], [text("b")], [text("c")], [text("d")]],
        rows: [[[text("1")], [{ kind: "strong", children: [text("2")] }], [{ kind: "code", text: "3" }], [text("4")]]],
      },
    ]);
  },

  "a rule"() {
    assert.deepEqual(parseMarkdown("a\n\n---\n\nb"), [paragraph(text("a")), { kind: "rule" }, paragraph(text("b"))]);
  },

  "links: inline, reference, bare URLs, www and email"() {
    assert.deepEqual(parseMarkdown("[the guide](https://x.test/g)"), [
      paragraph(link("https://x.test/g", text("the guide"))),
    ]);
    assert.deepEqual(parseMarkdown("[ref][1]\n\n[1]: https://x.test"), [
      paragraph(link("https://x.test/", text("ref"))),
    ]);
    assert.deepEqual(parseMarkdown("see https://x.test/a?b=1&c=2, www.x.test and a@b.test"), [
      paragraph(
        text("see "),
        link("https://x.test/a?b=1&c=2", text("https://x.test/a?b=1&c=2")),
        text(", "),
        link("http://www.x.test/", text("www.x.test")),
        text(" and "),
        link("mailto:a@b.test", text("a@b.test")),
      ),
    ]);
  },

  "a link with no label shows its URL; a link can't hold a link"() {
    assert.deepEqual(parseMarkdown("[](https://x.test/a)"), [
      paragraph(link("https://x.test/a", text("https://x.test/a"))),
    ]);
    assert.deepEqual(parseMarkdown("[![alt](https://x.test/p.png) more](https://x.test/out)"), [
      paragraph(link("https://x.test/out", text("alt more"))),
    ]);
  },

  "an image becomes a link to it, labelled with its alt text, and is never loaded"() {
    assert.deepEqual(parseMarkdown("![a *cat*](https://x.test/c.png)"), [
      paragraph(link("https://x.test/c.png", text("a "), { kind: "em", children: [text("cat")] })),
    ]);
    assert.deepEqual(parseMarkdown("![](https://x.test/c.png)"), [
      paragraph(link("https://x.test/c.png", text("https://x.test/c.png"))),
    ]);
  },

  "a link or image to an unsafe URL becomes its text"() {
    const unsafe = [
      "javascript:alert(1)",
      "JaVaScRiPt:alert(1)",
      "   javascript:alert(1)",
      "data:text/html;base64,PHNjcmlwdD4=",
      "vbscript:msgbox(1)",
      "/chat/3",
      "//x.test/a",
      "",
    ];
    for (const href of unsafe) {
      assert.deepEqual(parseMarkdown(`[x](${href})`), [paragraph(text("x"))], href);
      assert.deepEqual(parseMarkdown(`![x](${href})`), [paragraph(text("x"))], href);
    }
    assert.deepEqual(parseMarkdown("<javascript:alert(1)>"), [paragraph(text("javascript:alert(1)"))]);
  },

  "safeUrl takes absolute https, http and mailto URLs only"() {
    for (const href of [
      "javascript:alert(1)",
      " JAVASCRIPT:alert(1)",
      "java\tscript:alert(1)",
      "data:image/png;base64,AAAA",
      "vbscript:x",
      "file:///etc/passwd",
      "blob:https://x.test/1",
      "/chat/3",
      "chat/3",
      "//x.test",
      "#top",
      "",
      "http//x.test",
    ]) {
      assert.equal(safeUrl(href), null, JSON.stringify(href));
    }
    assert.equal(safeUrl("https://x.test/a b"), "https://x.test/a%20b");
    assert.equal(safeUrl("HTTP://X.test"), "http://x.test/");
    assert.equal(safeUrl("mailto:a@b.test"), "mailto:a@b.test");
  },

  "raw HTML is text, exactly as written"() {
    for (const source of [
      "<script>alert(1)</script>",
      "<img src=x onerror=alert(1)>",
      "<b>x</b> and <i>y</i>",
      '<a href="javascript:alert(1)">x</a>',
    ]) {
      assert.deepEqual(parseMarkdown(source), [paragraph(text(source))], source);
    }
    assert.deepEqual(parseMarkdown("<div>\n<p>hi</p>\n</div>"), [
      paragraph(text("<div>"), lineBreak, text("<p>hi</p>"), lineBreak, text("</div>")),
    ]);
    assert.deepEqual(parseMarkdown("| a |\n|---|\n| <img src=x onerror=alert(1)> |")[0].rows, [
      [[text("<img src=x onerror=alert(1)>")]],
    ]);
  },

  "text as written: ampersands, angle brackets, underscores in words, non-ASCII"() {
    for (const source of ["AT&T a < b > c", "snake_case_name", "ünïcødé — 日本語 🙂", "&amp; &lt;"]) {
      assert.deepEqual(parseMarkdown(source), [paragraph(text(source))], source);
    }
  },

  "sameBlock: the same for the same text, and different for any change to a block"() {
    const pairs = [
      ["a", "b"],
      ["# a", "## a"],
      ["**a**", "*a*"],
      ["a\nb", "a b"],
      ["[l](https://x.test/a)", "[l](https://x.test/b)"],
      ["```js\nx\n```", "```ts\nx\n```"],
      ["3. a", "4. a"],
      ["- a\n- b", "- a\n\n- b"],
      ["- [x] a", "- [ ] a"],
      ["- a\n  - b", "- a\n  - c"],
      ["| a |\n|:-:|\n| 1 |", "| a |\n|--:|\n| 1 |"],
      ["| a |\n|---|\n| 1 |", "| a |\n|---|\n| 1 |\n| 2 |"],
    ];
    for (const [one, other] of pairs) {
      const [a] = parseMarkdown(one);
      const [b] = parseMarkdown(other);
      assert.ok(sameBlock(a, parseMarkdown(one)[0]), one);
      assert.ok(!sameBlock(a, b), `${one} vs ${other}`);
    }
    // The finished blocks of a streaming reply stay the same as the tail grows.
    const before = parseMarkdown(SAMPLE.slice(0, 400));
    const after = parseMarkdown(SAMPLE.slice(0, 401));
    assert.ok(before.slice(0, -1).every((block, index) => sameBlock(block, after[index])));
  },

  "random input and every prefix of a streamed reply: blocks only, links only to safe URLs"() {
    // mulberry32, a fixed seed, so a failure reproduces.
    let seed = 0x5eed;
    const random = () => {
      seed = (seed + 0x6d2b79f5) | 0;
      let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
    const pieces = [
      ..."*_`[]()<>!#|-:\\~ \n",
      "\n\n",
      "```",
      "    ",
      "> ",
      "1. ",
      "- [ ] ",
      "a",
      "bc",
      "javascript:",
      "https://x.test",
      "<script>",
      "&amp;",
      "|---|",
    ];
    const inputs = [];
    for (let n = 0; n < 5000; n += 1) {
      const length = Math.floor(random() * 60);
      inputs.push(Array.from({ length }, () => pieces[Math.floor(random() * pieces.length)]).join(""));
    }
    for (let end = 0; end <= SAMPLE.length; end += 1) inputs.push(SAMPLE.slice(0, end));
    for (const input of inputs) {
      let hrefs;
      try {
        hrefs = walk(parseMarkdown(input));
      } catch (err) {
        throw new Error(`input ${JSON.stringify(input)}: ${err.message}`);
      }
      for (const href of hrefs) assert.match(href, /^(https?:\/\/|mailto:)/, JSON.stringify(input));
    }
    // The whole sample links its bare URL, the guide and the image, and not the javascript: link.
    assert.deepEqual(walk(parseMarkdown(SAMPLE)), [
      "https://example.com/docs?a=1&b=2",
      "https://example.com/guide",
      "https://example.com/p.png",
    ]);
  },
};

for (const [name, run] of Object.entries(tests)) test(name, run);

/** The wiki links `text` holds, as the wiki's page view parses it: their paths, sorted, once each. */
function wikiTargets(text) {
  const paths = new Set();
  const inline = (node) => {
    if (node.kind === "wikilink") paths.add(node.path);
    if ("children" in node) node.children.forEach(inline);
  };
  const block = (node) => {
    if (node.kind === "quote") node.children.forEach(block);
    else if (node.kind === "list") for (const entry of node.items) entry.children.forEach(block);
    else if (node.kind === "table") [node.header, ...node.rows].flat(2).forEach(inline);
    else if ("children" in node) node.children.forEach(inline);
  };
  parseMarkdown(text, { wikiLinks: true }).forEach(block);
  return [...paths].sort();
}

// The cases the server's link parser has too (crates/directord/src/wiki/links.rs).
test("a wiki link is a path in double brackets outside code", () => {
  const text = [
    "See [[how/release]] and [[ops/keys|the keys]], twice: [[how/release]].",
    "Not `[[in/code]]`, nor ``a ` [[in/double]]``, nor [[Bad Path]] or [[]].",
    "[[a|b|c]], [[ spaced/path ]] and [[x/y]]trailing; ```inline [[in/span]]```",
    "```rust",
    "[[in/fence]]",
    "```",
    "~~~~",
    "[[in/tilde]]",
    "~~~",
    "~~~~",
    "`unclosed [[after/tick]]",
    "```x``` [[after/span]]",
  ].join("\n");
  assert.deepEqual(wikiTargets(text), [
    "a",
    "after/span",
    "after/tick",
    "how/release",
    "ops/keys",
    "spaced/path",
    "x/y",
  ]);
});

test("a wiki link shows its label, or its path, and only when asked for", () => {
  assert.deepEqual(parseMarkdown("Go to [[ops/keys|the keys]] or [[index]].", { wikiLinks: true }), [
    paragraph(
      text("Go to "),
      { kind: "wikilink", path: "ops/keys", children: [text("the keys")] },
      text(" or "),
      { kind: "wikilink", path: "index", children: [text("index")] },
      text("."),
    ),
  ]);
  assert.deepEqual(parseMarkdown("Go to [[index]]."), [paragraph(text("Go to [[index]]."))]);
  // Inside a link's label it stays text: a link can't hold a link.
  assert.deepEqual(parseMarkdown("[see [[index]]](https://example.com/)", { wikiLinks: true }), [
    paragraph(link("https://example.com/", text("see [[index]]"))),
  ]);
});

test("a wiki path is what the server's check_path takes", () => {
  assert.equal(wikiPath(" how/release "), "how/release");
  assert.equal(wikiPath("a.b_c-d/0"), "a.b_c-d/0");
  for (const bad of ["", "How", "a//b", "/a", "a/", "a/./b", "a/../b", "a b", "a".repeat(201)]) {
    assert.equal(wikiPath(bad), null, bad);
  }
});
