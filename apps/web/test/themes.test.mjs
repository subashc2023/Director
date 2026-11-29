// Guards the theme data and app.css.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "vitest";
import { ACCENTS, PALETTES, themeTokens } from "../app/themes.ts";
import { cssProblems, themeProblems } from "../app/theme-check.ts";

const LAYOUT_VARS = [
  ...["bar", "chat-width", "left-w", "right-w", "left-open-w", "right-open-w", "left-phone-w", "avatar", "table-bg"],
  ...["cols-1", "cols-2", "cols-3", "side-1", "side-2", "stack-1", "stack-2", "timeline-h", "labels-w"].map(
    (name) => `team-${name}`,
  ),
  ...["top", "right", "bottom", "left"].map((edge) => `safe-${edge}`),
  ...["radius-sm", "radius", "radius-lg"],
  ...[1, 2, 3, 4, 5, 6, 7, 8, 9].map((step) => `space-${step}`),
  ...["xs", "sm", "md", "lg", "xl", "2xl"].map((size) => `text-${size}`),
];

test("every palette and accent combination is a valid theme, tinted and plain", () => {
  for (const tinted of [true, false]) {
    const problems = themeProblems(PALETTES, ACCENTS, (palette, accent) => themeTokens(palette, accent, tinted));
    assert.equal(
      problems.length,
      0,
      `${tinted ? "tinted" : "plain"}: ${problems.length} problem(s)\n  ${problems.join("\n  ")}`,
    );
  }
});

test("a tinted theme's backgrounds lean toward the accent; Mono, a coloured palette and Plain keep the palette's", () => {
  const [zinc, navy] = ["zinc", "navy"].map((id) =>
    PALETTES.find((palette) => palette.mode === "dark" && palette.id === id),
  );
  const [amber, mono] = ["amber", "mono"].map((id) => ACCENTS.find((accent) => accent.id === id));
  const surface = (palette, accent, tinted) => themeTokens(palette, accent, tinted).surface;
  assert.notEqual(surface(zinc, amber, true), zinc.colors.surface);
  assert.equal(surface(zinc, amber, false), zinc.colors.surface);
  assert.equal(surface(zinc, mono, true), zinc.colors.surface);
  assert.equal(surface(navy, amber, true), navy.colors.surface);
  // Text stays the palette's, so it reads as it did.
  assert.equal(themeTokens(zinc, amber, true).fg, zinc.colors.fg);
});

test("green is success's: an accent near it is refused, in both modes", () => {
  const green = { id: "green", label: "Green", light: "#15803d", dark: "#4ade80" };
  const problems = themeProblems(PALETTES, [green], themeTokens);
  for (const palette of PALETTES) {
    const label = `${palette.mode}/${palette.id} + green: accent vs success distance is`;
    assert.ok(
      problems.some((problem) => problem.startsWith(label)),
      `${label} … is missing`,
    );
  }
  assert.equal(
    ACCENTS.some((accent) => accent.id === "green"),
    false,
  );
});

test("a project's colour is never the accent's: Blue's projects skip the blue the others start with", () => {
  const dark = PALETTES.find((palette) => palette.mode === "dark");
  const hues = (id) => {
    const tokens = themeTokens(
      dark,
      ACCENTS.find((accent) => accent.id === id),
    );
    return [tokens["hue-1"], tokens["hue-2"], tokens["hue-3"], tokens["hue-4"]];
  };
  assert.equal(hues("amber")[0], "#60a5fa");
  assert.equal(hues("blue").includes("#60a5fa"), false);
  assert.equal(new Set(hues("blue")).size, 4);
  // A theme the pool can't serve is named, not let through: every project colour is near this accent or a state.
  const purple = { id: "purple", label: "Purple", light: "#9333ea", dark: "#c084fc" };
  const crowded = themeProblems(
    [{ ...dark, colors: { ...dark.colors, info: "#60a5fa", success: "#bef264", danger: "#f9a8d4" } }],
    [purple],
    themeTokens,
  );
  assert.ok(
    crowded.some((problem) => /hue-\d vs \S+ distance is/.test(problem)),
    crowded.join("\n"),
  );
});

test("spacing and type take a step: a raw length is named; tokens, 0, 1px, em and calc of them pass", () => {
  const known = ["space-4", "text-sm", "bar"];
  assert.deepEqual(cssProblems(".a { padding: 10px; }", known), ["line 1: raw length 10px in padding"]);
  const lines = `.a {
  color: inherit;
  font-size: 0.8rem;
}`;
  assert.deepEqual(cssProblems(lines, known), ["line 3: raw length 0.8rem in font-size"]);
  assert.deepEqual(cssProblems(".a { margin-top: calc(-1 * 12px); }", known), [
    "line 1: raw length 12px in margin-top",
  ]);
  const fine = `.a { margin: 0 auto 1px; margin-left: -1px; gap: var(--space-4); font-size: var(--text-sm);
    padding: 0.5em calc(var(--bar) - 1px); width: 37px; --custom: 13px; }`;
  assert.deepEqual(cssProblems(fine, known), []);
});

test("the stylesheets have no colour literals, use only known variables, and take every spacing and type step from a token", () => {
  const tokenNames = Object.keys(themeTokens(PALETTES[0], ACCENTS[0]));
  const app = readFileSync(new URL("../app/app.css", import.meta.url), "utf8");
  // app.css only lists the files of styles/, in the cascade's order.
  const files = [...app.matchAll(/^@import "\.\/(styles\/[\w-]+\.css)";$/gm)].map((match) => match[1]);
  assert.ok(files.length > 1, "app.css imports the files of styles/");
  assert.equal(
    app
      .replace(/\/\*[\s\S]*?\*\//g, "")
      .replace(/^@import "[^"]+";$/gm, "")
      .trim(),
    "",
    "app.css holds only imports",
  );
  assert.deepEqual(
    [...files].sort(),
    readdirSync(new URL("../app/styles/", import.meta.url))
      .map((name) => `styles/${name}`)
      .sort(),
  );
  // The development-only style page's rules are held to the same.
  const problems = [...files, "routes/style.css"].flatMap((file) => {
    const css = readFileSync(new URL(`../app/${file}`, import.meta.url), "utf8");
    return cssProblems(css, [...tokenNames, ...LAYOUT_VARS]).map((problem) => `${file} ${problem}`);
  });
  assert.equal(problems.length, 0, `${problems.length} problem(s)\n  ${problems.join("\n  ")}`);
});

test("only corners.css rounds a corner, and only under Appearance → Corners → Round", () => {
  const styles = new URL("../app/styles/", import.meta.url);
  const strip = (css) => css.replace(/\/\*[\s\S]*?\*\//g, "");
  for (const name of readdirSync(styles).filter((name) => name !== "corners.css")) {
    const css = strip(readFileSync(new URL(name, styles), "utf8"));
    assert.doesNotMatch(css, /border-[a-z-]*radius\s*:/, `styles/${name} sets a radius; it belongs in corners.css`);
  }
  const corners = strip(readFileSync(new URL("corners.css", styles), "utf8"));
  // Each rule's selector, with any @media around it set aside.
  const selectors = [...corners.matchAll(/([^{}]+)\{[^{}]*\}/g)].map((match) => match[1].trim());
  assert.ok(selectors.length > 0);
  for (const selector of selectors) {
    assert.ok(selector.startsWith(':root[data-corners="round"]'), `not under Round: ${selector}`);
  }
});
