/*
 * Theme data. No runtime imports: this file is loaded by Vite and by Node's native type
 * stripping (test/themes.test.mjs), so it only uses erasable TypeScript.
 *
 * Palette ids are unique within a mode, not overall: light and dark may both have "zinc".
 * Look a palette up by (mode, id). `theme-check.ts` guards every palette x accent pair.
 */

export type ThemeMode = "light" | "dark";

export type TokenName =
  | "bg"
  | "surface"
  | "surface-2"
  | "raised"
  | "control"
  | "fg"
  | "fg-muted"
  | "danger"
  | "success"
  | "success-tint"
  | "danger-tint"
  | "info"
  | "info-tint"
  | "bubble"
  | "on-bubble"
  | "hue-1"
  | "hue-2"
  | "hue-3"
  | "hue-4"
  | "line"
  | "line-strong"
  | "accent"
  | "on-accent"
  | "accent-tint"
  | "shadow"
  | "backdrop";

/** Tokens computed from the palette and accent rather than listed in them. */
type Derived =
  | "accent"
  | "on-accent"
  | "accent-tint"
  | "bubble"
  | "on-bubble"
  | "hue-1"
  | "hue-2"
  | "hue-3"
  | "hue-4"
  | "success-tint"
  | "danger-tint"
  | "info-tint";

export interface Palette {
  id: string;
  label: string;
  mode: ThemeMode;
  /** Its backgrounds have a colour of their own, which they keep whatever the accent. */
  coloured?: true;
  colors: Record<Exclude<TokenName, Derived>, string>;
}

/** The accent fill on light palettes and on dark palettes. */
export interface Accent {
  id: string;
  label: string;
  light: string;
  dark: string;
}

export const DEFAULT_LIGHT = "zinc";
export const DEFAULT_DARK = "zinc";
export const DEFAULT_ACCENT = "amber";

export const PALETTES: readonly Palette[] = [
  {
    id: "zinc",
    label: "Zinc",
    mode: "light",
    colors: {
      bg: "#f4f4f5",
      surface: "#ffffff",
      "surface-2": "#e8e8eb",
      raised: "#ffffff",
      control: "#ffffff",
      fg: "#09090b",
      "fg-muted": "#52525b",
      danger: "#b91c1c",
      success: "#166534",
      info: "#0369a1",
      line: "#d4d4d8",
      "line-strong": "#84848e",
      shadow: "0 8px 30px rgb(9 9 11 / 12%)",
      backdrop: "rgb(9 9 11 / 45%)",
    },
  },
  {
    id: "stone",
    label: "Stone",
    mode: "light",
    colors: {
      bg: "#f5f5f4",
      surface: "#ffffff",
      "surface-2": "#e7e5e4",
      raised: "#ffffff",
      control: "#ffffff",
      fg: "#0c0a09",
      "fg-muted": "#57534e",
      danger: "#b91c1c",
      success: "#166534",
      info: "#0369a1",
      line: "#d6d3d1",
      "line-strong": "#87827d",
      shadow: "0 8px 30px rgb(12 10 9 / 12%)",
      backdrop: "rgb(12 10 9 / 45%)",
    },
  },
  {
    id: "zinc",
    label: "Zinc",
    mode: "dark",
    colors: {
      bg: "#18181b",
      surface: "#202024",
      "surface-2": "#2c2c31",
      raised: "#28282d",
      control: "#2c2c31",
      fg: "#fafafa",
      "fg-muted": "#a1a1aa",
      danger: "#f87171",
      success: "#4ade80",
      info: "#22d3ee",
      line: "#34343a",
      "line-strong": "#75757e",
      shadow: "0 8px 30px rgb(0 0 0 / 45%)",
      backdrop: "rgb(0 0 0 / 60%)",
    },
  },
  {
    id: "obsidian",
    label: "Obsidian",
    mode: "dark",
    colors: {
      bg: "#000000",
      surface: "#0a0a0b",
      "surface-2": "#1c1c1f",
      raised: "#141416",
      control: "#1c1c1f",
      fg: "#f4f4f5",
      "fg-muted": "#9a9aa3",
      danger: "#ff7a7a",
      success: "#4ade80",
      info: "#22d3ee",
      line: "#28282b",
      "line-strong": "#6a6a72",
      shadow: "0 8px 30px rgb(0 0 0 / 70%)",
      backdrop: "rgb(0 0 0 / 70%)",
    },
  },
  {
    id: "navy",
    label: "Navy",
    mode: "dark",
    coloured: true,
    colors: {
      bg: "#11161f",
      surface: "#18202c",
      "surface-2": "#232d3c",
      raised: "#1e2736",
      control: "#232d3c",
      fg: "#e8edf5",
      "fg-muted": "#9aa4b2",
      danger: "#ff8a80",
      success: "#4ade80",
      info: "#22d3ee",
      line: "#2a3442",
      "line-strong": "#6b7b92",
      shadow: "0 8px 30px rgb(0 0 0 / 45%)",
      backdrop: "rgb(0 0 0 / 60%)",
    },
  },
];

/**
 * No green: it means "worked", "done" and "online" (`success`), and theme-check.ts keeps accents away from it.
 * Links are written in the accent, so each reads as text (4.5:1) on every palette of its mode.
 */
export const ACCENTS: readonly Accent[] = [
  { id: "amber", label: "Amber", light: "#9a5f08", dark: "#f5b942" },
  { id: "blue", label: "Blue", light: "#2563eb", dark: "#60a5fa" },
  { id: "violet", label: "Violet", light: "#7c3aed", dark: "#a78bfa" },
  { id: "fuchsia", label: "Fuchsia", light: "#a21caf", dark: "#e879f9" },
  { id: "mono", label: "Mono", light: "#18181b", dark: "#e4e4e7" },
];

/**
 * The projects' colours (projects.ts), in order of preference. A theme takes the first four that
 * are `HUE_DISTANCE` from its accent, from the red, green and cyan of failed, worked and running,
 * and from each other: a project never looks like the accent or like a state.
 */
const HUES: Record<ThemeMode, readonly string[]> = {
  light: ["#2563eb", "#9333ea", "#c72da2", "#a16207", "#0b877c", "#7c4a1e"],
  dark: ["#60a5fa", "#c084fc", "#f9a8d4", "#fdba74", "#bef264", "#99f6e4"],
};
/** In OKLab, where black to white is about 1: closer than this, two colours read as one. */
export const HUE_DISTANCE = 0.1;

const INK = "#09090b";
const PAPER = "#ffffff";

function channel(hex: string, at: number): number {
  const v = parseInt(hex.slice(at, at + 2), 16) / 255;
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
  return 0.2126 * channel(hex, 1) + 0.7152 * channel(hex, 3) + 0.0722 * channel(hex, 5);
}

function oklab(hex: string): [number, number, number] {
  const r = channel(hex, 1);
  const g = channel(hex, 3);
  const b = channel(hex, 5);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

/** An OKLab colour as #rrggbb, held to what a screen can show. */
function hexOf(l: number, a: number, b: number): string {
  const [x, y, z] = [
    l + 0.3963377774 * a + 0.2158037573 * b,
    l - 0.1055613458 * a - 0.0638541728 * b,
    l - 0.0894841775 * a - 1.291485548 * b,
  ].map((root) => root ** 3) as [number, number, number];
  const linear = [
    4.0767416621 * x - 3.3077115913 * y + 0.2309699292 * z,
    -1.2684380046 * x + 2.6097574011 * y - 0.3413193965 * z,
    -0.0041960863 * x - 0.7034186147 * y + 1.707614701 * z,
  ];
  let out = "#";
  for (const value of linear) {
    const v = Math.min(1, Math.max(0, value));
    const encoded = v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
    out += Math.round(encoded * 255)
      .toString(16)
      .padStart(2, "0");
  }
  return out;
}

/**
 * How much of the accent's hue a tinted theme's backgrounds and lines take, as OKLab chroma: enough
 * to see that the page is the accent's, not enough to read as a colour.
 */
const LEAN: Record<ThemeMode, number> = { light: 0.008, dark: 0.014 };
/** The backgrounds and the line that lean; text and the strong line stay the palette's. */
const LEANING = ["bg", "surface", "surface-2", "raised", "control", "line"] as const;

/**
 * `grey` moved `chroma` toward `fill`'s hue at the same lightness, so what is read on it reads as
 * well as before. A grey accent (Mono) has no hue to lean toward.
 */
function lean(grey: string, fill: string, chroma: number): string {
  const [, fa, fb] = oklab(fill);
  const strength = Math.hypot(fa, fb);
  if (strength < 0.02) return grey;
  const [l, a, b] = oklab(grey);
  return hexOf(l, a + (fa / strength) * chroma, b + (fb / strength) * chroma);
}

/** How far apart two #rrggbb colours look: their distance in OKLab. */
export function distance(a: string, b: string): number {
  const [l1, a1, b1] = oklab(a);
  const [l2, a2, b2] = oklab(b);
  return Math.hypot(l1 - l2, a1 - a2, b1 - b2);
}

/**
 * Four of `HUES` that keep their distance from `taken` and from each other. A theme that leaves
 * fewer still gets four, and theme-check.ts then says which are too near what.
 */
function projectHues(mode: ThemeMode, taken: readonly string[]): string[] {
  const picked: string[] = [];
  for (const hue of HUES[mode]) {
    if (picked.length < 4 && [...taken, ...picked].every((other) => distance(hue, other) >= HUE_DISTANCE))
      picked.push(hue);
  }
  for (const hue of HUES[mode]) {
    if (picked.length < 4 && !picked.includes(hue)) picked.push(hue);
  }
  return picked;
}

function onAccent(accent: string): string {
  const l = luminance(accent);
  // WCAG ratio against each candidate; the larger wins.
  const ink = (l + 0.05) / (luminance(INK) + 0.05);
  const paper = 1.05 / (l + 0.05);
  return ink >= paper ? INK : PAPER;
}

/** How much of a status colour tints a tool call's block. */
const TINT = 0.14;
/** How much of the accent tints what is chosen: less, so muted text still reads on the Mono accent's grey. */
const CHOSEN_TINT = 0.12;
/**
 * How much of the accent fills the user's own messages. A dark palette's accent is a light colour,
 * made to be read on black: whole, a long message would glare, so it is deepened toward the surface.
 */
const BUBBLE: Record<ThemeMode, number> = { light: 1, dark: 0.4 };

/** `top` laid over `base` at `alpha`, as #rrggbb, so the contrast check can test the result. */
function mix(top: string, base: string, alpha: number): string {
  let out = "#";
  for (const at of [1, 3, 5]) {
    const value = alpha * parseInt(top.slice(at, at + 2), 16) + (1 - alpha) * parseInt(base.slice(at, at + 2), 16);
    out += Math.round(value).toString(16).padStart(2, "0");
  }
  return out;
}

/**
 * A theme's tokens. `tinted` leans a grey palette's backgrounds toward the accent (Appearance's
 * Backgrounds choice); without it, and on a palette with a colour of its own, they are the palette's.
 */
export function themeTokens(palette: Palette, accent: Accent, tinted = true): Record<TokenName, string> {
  const fill = palette.mode === "light" ? accent.light : accent.dark;
  const colors = { ...palette.colors };
  if (tinted && !palette.coloured) {
    for (const name of LEANING) colors[name] = lean(colors[name], fill, LEAN[palette.mode]);
  }
  const { surface, success, danger, info } = colors;
  const bubble = mix(fill, surface, BUBBLE[palette.mode]);
  const [hue1 = fill, hue2 = fill, hue3 = fill, hue4 = fill] = projectHues(palette.mode, [fill, success, danger, info]);
  return {
    ...colors,
    accent: fill,
    "on-accent": onAccent(fill),
    "accent-tint": mix(fill, surface, CHOSEN_TINT),
    bubble,
    "on-bubble": onAccent(bubble),
    "hue-1": hue1,
    "hue-2": hue2,
    "hue-3": hue3,
    "hue-4": hue4,
    "success-tint": mix(success, surface, TINT),
    "danger-tint": mix(danger, surface, TINT),
    "info-tint": mix(info, surface, TINT),
  };
}
