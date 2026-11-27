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
  | "tool"
  | "bubble"
  | "on-bubble"
  | "glow-1"
  | "glow-2"
  | "glow-3"
  | "glow-4"
  | "line"
  | "line-strong"
  | "accent"
  | "on-accent"
  | "accent-tint"
  | "seg-system"
  | "seg-tools"
  | "seg-messages"
  | "shadow"
  | "backdrop";

/** Tokens computed from the palette and accent rather than listed in them. */
type Derived =
  | "accent"
  | "on-accent"
  | "accent-tint"
  | "bubble"
  | "on-bubble"
  | "success-tint"
  | "danger-tint"
  | "info-tint";

export interface Palette {
  id: string;
  label: string;
  mode: ThemeMode;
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
      tool: "#6d28d9",
      "glow-1": "#1d4ed8",
      "glow-2": "#7e22ce",
      "glow-3": "#be185d",
      "glow-4": "#b03a0a",
      line: "#d4d4d8",
      "line-strong": "#85858f",
      "seg-system": "#3b6fb6",
      "seg-tools": "#8a56c4",
      "seg-messages": "#2f855a",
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
      tool: "#6d28d9",
      "glow-1": "#1d4ed8",
      "glow-2": "#7e22ce",
      "glow-3": "#be185d",
      "glow-4": "#b03a0a",
      line: "#d6d3d1",
      "line-strong": "#87827d",
      "seg-system": "#3b6fb6",
      "seg-tools": "#8a56c4",
      "seg-messages": "#2f855a",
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
      tool: "#c4b5fd",
      "glow-1": "#60a5fa",
      "glow-2": "#c084fc",
      "glow-3": "#f472b6",
      "glow-4": "#fb923c",
      line: "#34343a",
      "line-strong": "#75757e",
      "seg-system": "#6fa8e0",
      "seg-tools": "#bb96e0",
      "seg-messages": "#6cc3a0",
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
      tool: "#c4b5fd",
      "glow-1": "#60a5fa",
      "glow-2": "#c084fc",
      "glow-3": "#f472b6",
      "glow-4": "#fb923c",
      line: "#28282b",
      "line-strong": "#6a6a72",
      "seg-system": "#6fa8e0",
      "seg-tools": "#bb96e0",
      "seg-messages": "#6cc3a0",
      shadow: "0 8px 30px rgb(0 0 0 / 70%)",
      backdrop: "rgb(0 0 0 / 70%)",
    },
  },
  {
    id: "navy",
    label: "Navy",
    mode: "dark",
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
      tool: "#c4b5fd",
      "glow-1": "#60a5fa",
      "glow-2": "#c084fc",
      "glow-3": "#f472b6",
      "glow-4": "#fb923c",
      line: "#2a3442",
      "line-strong": "#6b7b92",
      "seg-system": "#6fa8e0",
      "seg-tools": "#bb96e0",
      "seg-messages": "#5dc09c",
      shadow: "0 8px 30px rgb(0 0 0 / 45%)",
      backdrop: "rgb(0 0 0 / 60%)",
    },
  },
];

/** No green: it means "worked", "done" and "online" (`success`), and theme-check.ts keeps accents away from it. */
export const ACCENTS: readonly Accent[] = [
  { id: "amber", label: "Amber", light: "#a8680a", dark: "#f5b942" },
  { id: "blue", label: "Blue", light: "#2563eb", dark: "#60a5fa" },
  { id: "violet", label: "Violet", light: "#7c3aed", dark: "#a78bfa" },
  { id: "mono", label: "Mono", light: "#18181b", dark: "#e4e4e7" },
];

const INK = "#09090b";
const PAPER = "#ffffff";

function channel(hex: string, at: number): number {
  const v = parseInt(hex.slice(at, at + 2), 16) / 255;
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
  return 0.2126 * channel(hex, 1) + 0.7152 * channel(hex, 3) + 0.0722 * channel(hex, 5);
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

export function themeTokens(palette: Palette, accent: Accent): Record<TokenName, string> {
  const fill = palette.mode === "light" ? accent.light : accent.dark;
  const { surface, success, danger, info } = palette.colors;
  const bubble = mix(fill, surface, BUBBLE[palette.mode]);
  return {
    ...palette.colors,
    accent: fill,
    "on-accent": onAccent(fill),
    "accent-tint": mix(fill, surface, CHOSEN_TINT),
    bubble,
    "on-bubble": onAccent(bubble),
    "success-tint": mix(success, surface, TINT),
    "danger-tint": mix(danger, surface, TINT),
    "info-tint": mix(info, surface, TINT),
  };
}
