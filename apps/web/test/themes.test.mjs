// Guards the theme data and app.css.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { ACCENTS, PALETTES, themeTokens } from "../app/themes.ts";
import { cssProblems, themeProblems } from "../app/theme-check.ts";

const LAYOUT_VARS = [
  ...["bar", "chat-width", "left-w", "right-w", "left-open-w", "right-open-w", "table-bg"],
  ...[1, 2, 3, 4, 5, 6, 7, 8, 9].map((step) => `space-${step}`),
  ...["xs", "sm", "md", "lg", "xl", "2xl"].map((size) => `text-${size}`),
];

test("every palette and accent combination is a valid theme", () => {
  const problems = themeProblems(PALETTES, ACCENTS, themeTokens);
  assert.equal(problems.length, 0, `${problems.length} problem(s)\n  ${problems.join("\n  ")}`);
});

test("app.css has no colour literals and uses only known variables", () => {
  const tokenNames = Object.keys(themeTokens(PALETTES[0], ACCENTS[0]));
  const css = readFileSync(new URL("../app/app.css", import.meta.url), "utf8");
  const problems = cssProblems(css, [...tokenNames, ...LAYOUT_VARS]);
  assert.equal(problems.length, 0, `${problems.length} problem(s)\n  ${problems.join("\n  ")}`);
});
