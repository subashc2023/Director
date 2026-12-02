import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { Route, Routes, useLocation } from "react-router";
import Wiki from "../app/routes/wiki";
import { wikiHref } from "../app/wiki-list";
import { InShell, shellState } from "./support/shell";

/** Where the router is, to see a redirect land. */
function Where() {
  const { pathname, search } = useLocation();
  return <p>at {pathname + search}</p>;
}

test("a link to the wiki with no page leads to its graph", () => {
  expect(wikiHref(3, null)).toBe("/wiki/graph?team=3");
  expect(wikiHref(3, "how/release notes")).toBe("/wiki?team=3&page=how%2Frelease%20notes");
});

test("the wiki with no page open shows its graph", async () => {
  render(
    <InShell value={shellState()} at="/wiki?team=3">
      <Routes>
        <Route path="/wiki" element={<Wiki />} />
        <Route path="/wiki/graph" element={<Where />} />
      </Routes>
    </InShell>,
  );
  expect(await screen.findByText("at /wiki/graph?team=3")).toBeTruthy();
});
