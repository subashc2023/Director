/*
 * Guards for "things that should differ never look the same", and for app.css using only the
 * theme's colours and the spacing and type steps. Pure functions: the data comes in as
 * parameters. Type-only imports, so Node can run this file with native type stripping.
 */
import type { Accent, Palette, TokenName } from "./themes";

type Tokens = Record<TokenName, string>;

const SURFACES: readonly TokenName[] = ["bg", "surface", "surface-2", "raised", "control"];
/**
 * The context meter's parts, side by side on a `surface-2` track: the system prompt and the tool
 * definitions, which a chat can't change, in two greys, and its messages in the accent.
 */
const SEGMENTS: readonly TokenName[] = ["line-strong", "fg-muted", "accent"];
/** A tool call's background when it is filled (running, ok or failed); its text and controls sit on it. */
const TINTS: readonly TokenName[] = ["success-tint", "danger-tint", "info-tint"];
/** What is chosen (a row, a card) is filled with this; its text, status dots and marks sit on it. */
const CHOSEN: readonly TokenName[] = ["accent-tint"];
/**
 * The stops of the gradient that "Thinking" is written in, each one text, and the projects'
 * colours on the Agents page's cards (projects.ts), a mark that needs 3:1.
 */
const GLOWS: readonly TokenName[] = ["glow-1", "glow-2", "glow-3", "glow-4"];

interface ContrastRule {
  fg: TokenName;
  on: readonly TokenName[];
  min: number;
}

// WCAG 2 contrast ratios. 7 / 4.5 are the AA-enhanced / AA text levels; 3 is WCAG 1.4.11
// (non-text contrast). The two small minimums only need to make a step visible at all.
const CONTRAST_RULES: readonly ContrastRule[] = [
  { fg: "fg", on: SURFACES, min: 7 },
  { fg: "fg-muted", on: SURFACES, min: 4.5 },
  { fg: "danger", on: SURFACES, min: 4.5 },
  { fg: "success", on: SURFACES, min: 4.5 },
  { fg: "info", on: [...SURFACES, ...TINTS], min: 4.5 },
  { fg: "fg", on: TINTS, min: 7 },
  { fg: "fg-muted", on: TINTS, min: 4.5 },
  { fg: "success", on: ["success-tint"], min: 4.5 },
  { fg: "danger", on: ["danger-tint"], min: 4.5 },
  { fg: "accent", on: [...SURFACES, ...TINTS, ...CHOSEN], min: 3 },
  { fg: "fg", on: CHOSEN, min: 7 },
  { fg: "fg-muted", on: CHOSEN, min: 4.5 },
  ...(["success", "danger", "info"] as const).map((fg): ContrastRule => ({ fg, on: CHOSEN, min: 3 })),
  { fg: "on-accent", on: ["accent"], min: 4.5 },
  { fg: "on-bubble", on: ["bubble"], min: 4.5 },
  ...GLOWS.map((fg): ContrastRule => ({ fg, on: SURFACES, min: 4.5 })),
  ...GLOWS.map((fg): ContrastRule => ({ fg, on: CHOSEN, min: 3 })),
  { fg: "line-strong", on: ["bg", "surface", "raised"], min: 3 },
  ...SEGMENTS.map((fg): ContrastRule => ({ fg, on: ["surface", "surface-2"], min: 3 })),
  { fg: "surface-2", on: ["surface"], min: 1.15 },
  { fg: "line", on: ["bg", "surface"], min: 1.3 },
];

// OKLab Euclidean distance (about 1 from black to white; 0.02 is a just-noticeable difference).
// Segments sit side by side in a bar, so 0.1 (clearly different hues or lightness) keeps three
// neighbours readable. Accent vs danger is stricter, 0.12, because mixing up "primary action"
// with "error" costs more than mixing up two meter segments; accent vs success is the same, so
// green stays the colour of "worked" and never the user's own. `info` (running) sits beside the
// accent (needs you, and the edge of the user's own messages), success and danger, so it keeps the
// segments' 0.1 from each.
const MIN_SEGMENT_DISTANCE = 0.1;
const MIN_ACCENT_STATUS_DISTANCE = 0.12;
const ACCENT_STATUSES: readonly TokenName[] = ["danger", "success"];
const INFO_NEIGHBOURS: readonly TokenName[] = ["accent", "success", "danger"];

const HEX = /^#[0-9a-f]{6}$/i;
const HEX_TOKENS: readonly TokenName[] = [
  "bg", "surface", "surface-2", "raised", "control", "fg", "fg-muted", "danger", "success", "info",
  "line", "line-strong", "accent", "on-accent", "bubble", "on-bubble", ...TINTS, ...CHOSEN, ...GLOWS,
];

function linear(hex: string, at: number): number {
  const v = parseInt(hex.slice(at, at + 2), 16) / 255;
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
  return 0.2126 * linear(hex, 1) + 0.7152 * linear(hex, 3) + 0.0722 * linear(hex, 5);
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
}

function oklab(hex: string): [number, number, number] {
  const r = linear(hex, 1);
  const g = linear(hex, 3);
  const b = linear(hex, 5);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function distance(a: string, b: string): number {
  const [l1, a1, b1] = oklab(a);
  const [l2, a2, b2] = oklab(b);
  return Math.hypot(l1 - l2, a1 - a2, b1 - b2);
}

export function themeProblems(
  palettes: readonly Palette[],
  accents: readonly Accent[],
  tokensFor: (palette: Palette, accent: Accent) => Tokens,
): string[] {
  const problems: string[] = [];
  for (const palette of palettes) {
    for (const accent of accents) {
      const label = `${palette.mode}/${palette.id} + ${accent.id}`;
      const t = tokensFor(palette, accent);
      const malformed = HEX_TOKENS.filter((name) => !HEX.test(t[name]));
      if (malformed.length > 0) {
        for (const name of malformed) problems.push(`${label}: ${name} is "${t[name]}", needs #rrggbb`);
        continue;
      }
      for (const rule of CONTRAST_RULES) {
        for (const on of rule.on) {
          const ratio = contrast(t[rule.fg], t[on]);
          if (ratio < rule.min) {
            problems.push(`${label}: ${rule.fg} on ${on} is ${ratio.toFixed(2)}, needs ${rule.min}`);
          }
        }
      }
      for (const [i, a] of SEGMENTS.entries()) {
        for (const b of SEGMENTS.slice(i + 1)) {
          const d = distance(t[a], t[b]);
          if (d < MIN_SEGMENT_DISTANCE) {
            problems.push(`${label}: ${a} vs ${b} distance is ${d.toFixed(3)}, needs ${MIN_SEGMENT_DISTANCE}`);
          }
        }
      }
      for (const status of ACCENT_STATUSES) {
        const d = distance(t.accent, t[status]);
        if (d < MIN_ACCENT_STATUS_DISTANCE) {
          problems.push(`${label}: accent vs ${status} distance is ${d.toFixed(3)}, needs ${MIN_ACCENT_STATUS_DISTANCE}`);
        }
      }
      for (const other of INFO_NEIGHBOURS) {
        const d = distance(t.info, t[other]);
        if (d < MIN_SEGMENT_DISTANCE) {
          problems.push(`${label}: info vs ${other} distance is ${d.toFixed(3)}, needs ${MIN_SEGMENT_DISTANCE}`);
        }
      }
    }
  }
  return problems;
}

const COLOR_FUNCTION = /(?<![\w-])(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/gi;
const HEX_COLOR = /#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{4}|[0-9a-f]{3})(?![\w-])/gi;
// System colours (Canvas, CanvasText, ...), transparent, currentColor and inherit are allowed.
const NAMED_COLOR =
  /(?<![\w-])(?:white|black|red|green|blue|gray|grey|yellow|orange|purple|pink|silver|navy)(?![\w-])/gi;
const VAR_USE = /var\(\s*--([\w-]+)/g;
/** The properties that take spacing and type steps: `--space-*` and `--text-*` (app.css's :root). */
const STEPPED = /^(?:font-size|padding(?:-[a-z-]+)?|margin(?:-[a-z-]+)?|gap|row-gap|column-gap)$/;
// A length other than em (prose spacing that scales with its text), standing alone in the value.
const RAW_LENGTH = /(?<![\w.#-])-?(\d*\.?\d+)(px|rem|vw|vh|vmin|vmax|dvh|svh|lvh|%|ch|ex|lh|pt|pc|cm|mm|in)(?![\w-])/gi;

/** Blank out comments, keeping newlines so offsets still map to lines. */
function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, " "));
}

/** Blank string and url() contents: "red" in `content` and `url(#grad)` are not colours. */
function blankOpaque(text: string): string {
  return text
    .replace(/"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'/g, (m) => m.replace(/[^\n]/g, " "))
    .replace(/url\([^)]*\)/gi, (m) => m.replace(/[^\n]/g, " "));
}

interface Declaration {
  property: string;
  value: string;
  offset: number;
}

/**
 * Declaration values: text between `:` and the next top-level `;` or `}`. A segment that ends
 * in `{` is a selector or at-rule prelude and is dropped, which is why `#left-sidebar {` never
 * counts as a hex colour.
 */
function declarations(text: string): Declaration[] {
  const found: Declaration[] = [];
  let start = 0;
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "(") depth++;
    else if (c === ")") depth = Math.max(0, depth - 1);
    else if (depth > 0) continue;
    else if (c === "{") start = i + 1;
    else if (c === ";" || c === "}") {
      const segment = text.slice(start, i);
      const colon = segment.indexOf(":");
      if (colon >= 0 && !segment.trimStart().startsWith("@")) {
        found.push({ property: segment.slice(0, colon).trim(), value: segment.slice(colon + 1), offset: start + colon + 1 });
      }
      start = i + 1;
    }
  }
  return found;
}

export function cssProblems(css: string, knownVars: readonly string[]): string[] {
  const text = stripComments(css);
  const lineAt = (offset: number) => text.slice(0, offset).split("\n").length;
  const found: { offset: number; message: string }[] = [];

  for (const { property, value, offset } of declarations(blankOpaque(text))) {
    for (const re of [HEX_COLOR, COLOR_FUNCTION, NAMED_COLOR]) {
      for (const m of value.matchAll(re)) {
        const literal = m[0].endsWith("(") ? m[0].slice(0, -1) + "()" : m[0];
        found.push({ offset: offset + (m.index ?? 0), message: `colour literal ${literal}` });
      }
    }
    // Spacing and type are steps: a token, 0, 1px (a hairline) or em; calc() and the like too.
    if (STEPPED.test(property)) {
      for (const m of value.matchAll(RAW_LENGTH)) {
        const hairline = m[2]?.toLowerCase() === "px" && (m[1] === "0" || m[1] === "1");
        if (!hairline) found.push({ offset: offset + (m.index ?? 0), message: `raw length ${m[0]} in ${property}` });
      }
    }
  }
  for (const m of text.matchAll(VAR_USE)) {
    const name = m[1] ?? "";
    if (!knownVars.includes(name)) {
      found.push({ offset: m.index ?? 0, message: `unknown variable --${name}` });
    }
  }
  return found
    .sort((a, b) => a.offset - b.offset)
    .map(({ offset, message }) => `line ${lineAt(offset)}: ${message}`);
}
