// Checks that plans/README.md indexes every plan: each plans/*.md has a row, and each row's link
// leads to a plan that exists. Run first by `pnpm check`.
import { readdirSync, readFileSync } from "node:fs";

const dir = new URL("../plans/", import.meta.url);
const plans = readdirSync(dir).filter((name) => name.endsWith(".md") && name !== "README.md");
const index = readFileSync(new URL("README.md", dir), "utf8");
const rows = [...index.matchAll(/^\| \[[^\]]+\]\(([^)]+)\)/gm)].map((match) => match[1]);

const problems = [
  ...plans.filter((plan) => !rows.includes(plan)).map((plan) => `${plan} has no row`),
  ...rows.filter((row) => !plans.includes(row)).map((row) => `a row links to ${row}, which isn't a plan`),
];
if (problems.length > 0) {
  console.error(`plans/README.md is out of date:\n${problems.map((p) => `  - ${p}`).join("\n")}`);
  process.exit(1);
}
