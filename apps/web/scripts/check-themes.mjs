// Guards the theme data and app.css. `--themes-only` skips the CSS half.
import { readFileSync } from "node:fs";
import { ACCENTS, PALETTES, themeTokens } from "../app/themes.ts";
import { cssProblems, themeProblems } from "../app/theme-check.ts";

const LAYOUT_VARS = ["bar", "chat-width", "left-w", "right-w", "left-open-w", "right-open-w"];
const themesOnly = process.argv.includes("--themes-only");

let failed = false;

const themes = themeProblems(PALETTES, ACCENTS, themeTokens);
const combos = PALETTES.length * ACCENTS.length;
if (themes.length > 0) {
  failed = true;
  console.error(`themes: ${themes.length} problem(s)`);
  for (const p of themes) console.error(`  ${p}`);
} else {
  console.log(`themes: OK (${combos} palette x accent combinations)`);
}

if (!themesOnly) {
  const tokenNames = Object.keys(themeTokens(PALETTES[0], ACCENTS[0]));
  const css = readFileSync(new URL("../app/app.css", import.meta.url), "utf8");
  const problems = cssProblems(css, [...tokenNames, ...LAYOUT_VARS]);
  if (problems.length > 0) {
    failed = true;
    console.error(`app.css: ${problems.length} problem(s)`);
    for (const p of problems) console.error(`  ${p}`);
  } else {
    console.log("app.css: OK (no colour literals, all variables known)");
  }
}

process.exit(failed ? 1 : 0);
