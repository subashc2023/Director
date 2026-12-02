import { useEffect, useMemo, useState } from "react";
import { Link } from "react-router";
import type { WikiGraph } from "../bindings/WikiGraph";
import { Loaded, useLoad } from "../load";
import { openLeft, usePrefs } from "../prefs";
import { bounds, type GraphLink, type GraphNode, layout, neighbours, radius, settle } from "../wiki-graph";
import { useWikiPlace, WikiTeamSelect, wikiHref } from "../wiki-list";

export const handle = { title: "Wiki graph", fill: true };

/** Ticks of the layout run each frame until it settles. */
const TICKS_PER_FRAME = 10;
/** Room around the dots, in pixels, for their labels. */
const MARGIN = 60;
/** Up to this many pages, every dot is labelled; past it, only the most linked to. */
const ALL_LABELS = 60;
/** How many of the most linked-to pages keep their label in a larger graph. */
const TOP_LABELS = 25;

/**
 * The wiki of `?team=<id>` as a graph (`GET .../wiki/graph`): its pages as dots, sized by how many
 * pages link to them, and its links as lines, laid out by a force simulation that runs until it
 * settles (`wiki-graph.ts`). `index` is in the middle; the manual's pages are grey and pages that
 * links lead to but don't exist are hollow. Pointing at a dot names it and lights its links; a dot
 * opens its page. It is the wiki's first view (`wikiHref` with no page); the pages are listed in the
 * left sidebar.
 */
export default function WikiGraphPage() {
  const { team } = useWikiPlace();
  const [graph, reload] = useLoad<WikiGraph>(team === null ? null : `/teams/${team}/wiki/graph`);
  if (graph.status !== "ready" || team === null) {
    return (
      <div className="wiki-graph-wait">
        {team === null ? <p className="muted">Loading…</p> : <Loaded what="the graph" state={graph} retry={reload} />}
      </div>
    );
  }
  return <GraphView key={team} team={team} graph={graph.data} />;
}

function GraphView({ team, graph }: { team: number; graph: WikiGraph }) {
  const laid = useMemo(() => layout(graph), [graph]);
  const [, setFrame] = useState(0);
  const [pointed, setPointed] = useState<string | null>(null);
  const { leftOpen } = usePrefs();
  useEffect(() => {
    let frame = 0;
    const step = () => {
      const settled = settle(laid, TICKS_PER_FRAME);
      setFrame((n) => n + 1);
      if (!settled) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => {
      cancelAnimationFrame(frame);
      laid.simulation.stop();
    };
  }, [laid]);
  const labelled = useMemo(() => {
    if (laid.nodes.length <= ALL_LABELS) return new Set(laid.nodes.map((node) => node.path));
    const most = [...laid.nodes].sort((a, b) => b.linksIn - a.linksIn).slice(0, TOP_LABELS);
    return new Set(most.map((node) => node.path));
  }, [laid]);
  const lit = pointed === null ? null : neighbours(laid.links, pointed);
  const [left, top, width, height] = bounds(laid.nodes, MARGIN);
  const pages = graph.nodes.filter((node) => !node.missing).length;

  return (
    <div className="wiki-graph">
      <div className="row wiki-graph-head">
        <WikiTeamSelect team={team} />
        {!leftOpen && (
          <button type="button" onClick={openLeft}>
            Pages
          </button>
        )}
        <span className="muted small">
          {pages} pages, {graph.links.length} links
        </span>
      </div>
      <div className="wiki-graph-canvas">
        <svg
          width={width}
          height={height}
          viewBox={`${left} ${top} ${width} ${height}`}
          role="group"
          aria-label="The wiki's pages and their links"
        >
          <g className="graph-links">
            {laid.links.map((link) => (
              <line
                key={`${link.source.path}>${link.target.path}`}
                x1={link.source.x}
                y1={link.source.y}
                x2={link.target.x}
                y2={link.target.y}
                className={pointed === null ? undefined : touches(link, pointed) ? "lit" : "faded"}
              />
            ))}
          </g>
          {laid.nodes.map((node) => (
            <Dot
              key={node.path}
              node={node}
              team={team}
              label={labelled.has(node.path) || node.path === pointed}
              faded={lit !== null && !lit.has(node.path)}
              onPoint={setPointed}
            />
          ))}
        </svg>
      </div>
    </div>
  );
}

/** Whether `link` starts or ends at page `path`. */
function touches(link: GraphLink, path: string): boolean {
  return link.source.path === path || link.target.path === path;
}

/** A page's dot and label, a link to the page. */
function Dot({
  node,
  team,
  label,
  faded,
  onPoint,
}: {
  node: GraphNode;
  team: number;
  label: boolean;
  faded: boolean;
  onPoint: (path: string | null) => void;
}) {
  const kind = node.missing ? "missing" : node.manual ? "manual" : node.path === "index" ? "index" : "page";
  const r = radius(node);
  return (
    <g transform={`translate(${node.x ?? 0},${node.y ?? 0})`}>
      <Link
        to={wikiHref(team, node.path)}
        className={`graph-node ${kind}${faded ? " faded" : ""}`}
        aria-label={node.missing ? `${node.path}, no page yet` : node.path}
        onMouseEnter={() => onPoint(node.path)}
        onMouseLeave={() => onPoint(null)}
        onFocus={() => onPoint(node.path)}
        onBlur={() => onPoint(null)}
      >
        <circle r={r} />
        {label && (
          <text y={-r - 4} textAnchor="middle">
            {node.path}
          </text>
        )}
      </Link>
    </g>
  );
}
