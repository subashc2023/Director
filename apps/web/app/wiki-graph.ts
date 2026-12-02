// The wiki's graph laid out (routes/wiki-graph.tsx): its pages as dots, its links as lines, placed
// by d3-force's simulation, which the view steps a few ticks a frame until it settles. Plain .ts,
// so its tests run under Node.
import {
  forceCollide,
  forceLink,
  forceManyBody,
  forceSimulation,
  forceX,
  forceY,
  type Simulation,
  type SimulationLinkDatum,
  type SimulationNodeDatum,
} from "d3-force";
import type { WikiGraph } from "./bindings/WikiGraph";

/** The page every chat is told, pinned in the middle. */
const INDEX = "index";
/** Room kept clear around a dot, in pixels, so labels overlap less. */
const LABEL_ROOM = 14;
/** Where Director's own manual is (`wiki.rs`'s `MANUAL`). */
const MANUAL = "director/";

export interface GraphNode extends SimulationNodeDatum {
  path: string;
  /** No page has the path: only links lead to it. */
  missing: boolean;
  /** A page of Director's manual. */
  manual: boolean;
  /** How many pages link to it. */
  linksIn: number;
}

export interface GraphLink extends SimulationLinkDatum<GraphNode> {
  source: GraphNode;
  target: GraphNode;
}

export interface Layout {
  nodes: GraphNode[];
  links: GraphLink[];
  simulation: Simulation<GraphNode, GraphLink>;
}

/** A dot's radius: larger the more pages link to it. */
export function radius(node: GraphNode): number {
  return 3 + 2 * Math.sqrt(node.linksIn);
}

/**
 * `graph` as dots and lines, its simulation stopped for the caller to step (`settle`): links pull
 * their pages together, every page pushes the others away, a weak pull keeps pages without links
 * near the middle, and dots don't overlap. `index` is pinned at the origin.
 */
export function layout(graph: WikiGraph): Layout {
  const linksIn = new Map<string, number>();
  for (const link of graph.links) linksIn.set(link.to, (linksIn.get(link.to) ?? 0) + 1);
  const nodes: GraphNode[] = graph.nodes.map((node) => ({
    path: node.path,
    missing: node.missing,
    manual: node.path.startsWith(MANUAL),
    linksIn: linksIn.get(node.path) ?? 0,
    ...(node.path === INDEX ? { fx: 0, fy: 0 } : {}),
  }));
  const byPath = new Map(nodes.map((node) => [node.path, node]));
  const links: GraphLink[] = [];
  for (const link of graph.links) {
    const source = byPath.get(link.from);
    const target = byPath.get(link.to);
    if (source !== undefined && target !== undefined) links.push({ source, target });
  }
  const simulation = forceSimulation<GraphNode, GraphLink>(nodes)
    .force("link", forceLink<GraphNode, GraphLink>(links).distance(90))
    .force("charge", forceManyBody<GraphNode>().strength(-320))
    .force("x", forceX<GraphNode>(0).strength(0.05))
    .force("y", forceY<GraphNode>(0).strength(0.05))
    .force(
      "collide",
      forceCollide<GraphNode>((node) => radius(node) + LABEL_ROOM),
    )
    .stop();
  return { nodes, links, simulation };
}

/** Steps `layout` at most `ticks` times; whether it has settled. */
export function settle(layout: Layout, ticks: number): boolean {
  const { simulation } = layout;
  for (let i = 0; i < ticks && simulation.alpha() >= simulation.alphaMin(); i++) simulation.tick();
  return simulation.alpha() < simulation.alphaMin();
}

/** Half a label's width per character, in pixels: more than the small monospace text takes. */
const HALF_CHAR = 4;

/**
 * The box the dots and their labels take, with `margin` around it: its left, top, width and
 * height. A label is centred over its dot, so it reaches `HALF_CHAR` a character either side.
 */
export function bounds(nodes: GraphNode[], margin: number): [number, number, number, number] {
  if (nodes.length === 0) return [-margin, -margin, 2 * margin, 2 * margin];
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity];
  for (const node of nodes) {
    const x = node.x ?? 0;
    const y = node.y ?? 0;
    const r = radius(node);
    const wide = Math.max(r, node.path.length * HALF_CHAR);
    left = Math.min(left, x - wide);
    top = Math.min(top, y - r);
    right = Math.max(right, x + wide);
    bottom = Math.max(bottom, y + r);
  }
  return [left - margin, top - margin, right - left + 2 * margin, bottom - top + 2 * margin];
}

/** The paths of `path` and the pages it links to or is linked from. */
export function neighbours(links: GraphLink[], path: string): Set<string> {
  const near = new Set([path]);
  for (const link of links) {
    if (link.source.path === path) near.add(link.target.path);
    if (link.target.path === path) near.add(link.source.path);
  }
  return near;
}
