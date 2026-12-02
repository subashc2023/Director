// Tests for the wiki graph's layout (app/wiki-graph.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { bounds, layout, neighbours, radius, settle } from "../app/wiki-graph.ts";

const GRAPH = {
  nodes: [
    { path: "how/release", chars: 10, missing: false },
    { path: "index", chars: 20, missing: false },
    { path: "director/wiki", chars: 30, missing: false },
    { path: "lone", chars: 5, missing: false },
    { path: "ops/rollback", chars: 0, missing: true },
  ],
  links: [
    { from: "how/release", to: "index" },
    { from: "index", to: "how/release" },
    { from: "index", to: "ops/rollback" },
    { from: "how/release", to: "director/wiki" },
    { from: "index", to: "nowhere" },
  ],
};

test("the layout settles with index in the middle and every dot placed", () => {
  const laid = layout(GRAPH);
  let frames = 0;
  while (!settle(laid, 10)) frames += 1;
  assert.ok(frames < 100, `${frames} frames`);
  const index = laid.nodes.find((node) => node.path === "index");
  assert.deepEqual([index.x, index.y], [0, 0]);
  for (const node of laid.nodes) assert.ok(Number.isFinite(node.x) && Number.isFinite(node.y), node.path);
  // A link to a page the graph doesn't have is left out.
  assert.equal(laid.links.length, 4);
});

test("a dot knows its kind and grows with the pages linking to it", () => {
  const laid = layout(GRAPH);
  const at = (path) => laid.nodes.find((node) => node.path === path);
  assert.equal(at("how/release").linksIn, 1);
  assert.equal(at("lone").linksIn, 0);
  assert.ok(radius(at("how/release")) > radius(at("lone")));
  assert.equal(at("director/wiki").manual, true);
  assert.equal(at("ops/rollback").missing, true);
});

test("a page's neighbours are the pages it links to and from", () => {
  const laid = layout(GRAPH);
  assert.deepEqual([...neighbours(laid.links, "index")].sort(), ["how/release", "index", "ops/rollback"]);
  assert.deepEqual([...neighbours(laid.links, "lone")], ["lone"]);
});

test("the bounds hold every dot, its label and the margin", () => {
  const nodes = [
    { path: "a", x: -10, y: 5, linksIn: 0 },
    { path: "bcd", x: 20, y: -5, linksIn: 0 },
  ];
  // A dot's radius is 3; a label reaches 4 a character either side.
  assert.deepEqual(bounds(nodes, 10), [-24, -18, 66, 36]);
  assert.deepEqual(bounds([], 10), [-10, -10, 20, 20]);
});
