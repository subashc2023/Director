import { memo, type ReactNode } from "react";
import { CopyButton } from "./copy";
import { parseMarkdown, sameBlock, type Align, type Block, type Inline, type ListItem } from "./markdown";

/**
 * `text` rendered as markdown (`parseMarkdown`): never as HTML. Memoized on `text`, so a stored
 * reply doesn't re-parse while another streams. Links open in a new tab, with `noopener
 * noreferrer`, and show their URL on hover. Goes inside an element with the `md` class, which
 * app.css spaces the blocks in.
 */
export const Markdown = memo(function Markdown({ text }: { text: string }): ReactNode {
  return parseMarkdown(text).map((block, index) => <TopBlock key={index} block={block} />);
});

/**
 * A top-level block, rendered again only when its tree changed. A streaming reply is parsed whole
 * at each batch (whole-text rules, like a link whose definition comes later, stay right), but only
 * its last blocks change, so only they render. plans/markdown-rendering.md (Progress) has the
 * times per batch with and without this.
 */
const TopBlock = memo(
  function TopBlock({ block }: { block: Block }): ReactNode {
    return renderBlock(block, 0);
  },
  (before, after) => sameBlock(before.block, after.block),
);

/** A `#` is an <h3>, so the page's own headings (the wiki's page title is an <h2>) stay above it. */
const HEADING_TAGS = { 1: "h3", 2: "h4", 3: "h5", 4: "h6", 5: "h6", 6: "h6" } as const;

function renderBlocks(blocks: Block[]): ReactNode[] {
  return blocks.map(renderBlock);
}

function renderBlock(block: Block, key: number): ReactNode {
  switch (block.kind) {
    case "paragraph":
      return <p key={key}>{renderInlines(block.children)}</p>;
    case "heading": {
      const Heading = HEADING_TAGS[block.level];
      return <Heading key={key}>{renderInlines(block.children)}</Heading>;
    }
    case "code":
      return <CodeBlock key={key} lang={block.lang} text={block.text} />;
    case "quote":
      return <blockquote key={key}>{renderBlocks(block.children)}</blockquote>;
    case "list": {
      const className = block.loose ? "loose" : "tight";
      const items = block.items.map(renderItem);
      return block.ordered ? (
        <ol key={key} className={className} start={block.start}>
          {items}
        </ol>
      ) : (
        <ul key={key} className={className}>
          {items}
        </ul>
      );
    }
    case "table":
      return (
        <div key={key} className="table-scroll">
          <table>
            <thead>
              <tr>
                {block.header.map((cell, column) => (
                  <th key={column} className={alignClass(block.align[column])}>
                    {renderInlines(cell)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {block.rows.map((row, index) => (
                <tr key={index}>
                  {row.map((cell, column) => (
                    <td key={column} className={alignClass(block.align[column])}>
                      <div style={{ minWidth: `${Math.min(longestLine(cell), CELL_FLOOR)}ch` }}>
                        {renderInlines(cell)}
                      </div>
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case "rule":
      return <hr key={key} />;
  }
}

/**
 * In characters, the narrowest a body cell gets while its text is longer: a table fits its box by
 * narrowing columns down to their longest word, so a column of prose could end up a word per
 * line. With this floor the table scrolls sideways instead. The header row doesn't wrap.
 */
const CELL_FLOOR = 20;

/**
 * The cell's longest line in characters, which on this monospace page is its width in `ch`.
 * The floor is set on a block inside the cell: CSS 2.1 leaves `min-width` on a table cell
 * undefined, while a block's always counts toward the cell's narrowest width.
 */
function longestLine(inlines: Inline[]): number {
  let longest = 0;
  let line = 0;
  const walk = (nodes: Inline[]) => {
    for (const node of nodes) {
      if (node.kind === "text" || node.kind === "code") line += node.text.length;
      else if (node.kind === "break") {
        longest = Math.max(longest, line);
        line = 0;
      } else walk(node.children);
    }
  };
  walk(inlines);
  return Math.max(longest, line);
}

function alignClass(align: Align | undefined): string | undefined {
  return align === null || align === undefined ? undefined : `align-${align}`;
}

/** A task item's box sits at the start of its first paragraph, so it shares the text's line. */
function renderItem(item: ListItem, key: number): ReactNode {
  if (item.checked === null) return <li key={key}>{renderBlocks(item.children)}</li>;
  const box = <input type="checkbox" checked={item.checked} disabled aria-label={item.checked ? "Done" : "Not done"} />;
  const [first, ...rest] = item.children;
  return (
    <li key={key} className="task">
      {first?.kind === "paragraph" ? (
        <>
          <p>
            {box}
            {renderInlines(first.children)}
          </p>
          {renderBlocks(rest)}
        </>
      ) : (
        <>
          {box}
          {renderBlocks(item.children)}
        </>
      )}
    </li>
  );
}

function renderInlines(inlines: Inline[]): ReactNode[] {
  return inlines.map(renderInline);
}

function renderInline(inline: Inline, key: number): ReactNode {
  switch (inline.kind) {
    // A string child: React escapes it.
    case "text":
      return inline.text;
    case "strong":
      return <strong key={key}>{renderInlines(inline.children)}</strong>;
    case "em":
      return <em key={key}>{renderInlines(inline.children)}</em>;
    case "del":
      return <del key={key}>{renderInlines(inline.children)}</del>;
    case "code":
      return <code key={key}>{inline.text}</code>;
    case "link":
      return (
        <a key={key} href={inline.href} title={inline.href} target="_blank" rel="noopener noreferrer">
          {renderInlines(inline.children)}
        </a>
      );
    case "break":
      return <br key={key} />;
  }
}

/** A code block: its language and a Copy button on its top line, then the code, which scrolls sideways. */
function CodeBlock({ lang, text }: { lang: string | null; text: string }) {
  return (
    <div className="code-block">
      <div className="code-head">
        <span>{lang}</span>
        <CopyButton text={text} />
      </div>
      <pre>
        <code>{text}</code>
      </pre>
    </div>
  );
}
