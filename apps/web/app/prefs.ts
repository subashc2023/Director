import { useSyncExternalStore } from "react";
import { ACCENTS, DEFAULT_ACCENT, DEFAULT_DARK, DEFAULT_LIGHT, PALETTES, themeTokens, type ThemeMode } from "./themes";
import { readShares } from "./split";

/**
 * Per-device preferences, kept in localStorage: the theme, whether its backgrounds lean toward the
 * accent, square or round corners, how tool calls and the user's own messages show, the chat width, which sidebars are open, how wide, which right-hand tab is
 * showing, which chat groups are folded, and how the team page's panes share it.
 * Storage can be blocked or hold junk, so every read and write is guarded and falls back to the
 * defaults.
 */

/** Light, dark, or whichever the device prefers. */
export type Theme = "system" | ThemeMode;
/** A stored tab that is gone (the Context tab, now part of Config) falls back to the default. */
export const RIGHT_TABS = ["config", "tools", "tasks"] as const;
export type RightTab = (typeof RIGHT_TABS)[number];
/**
 * How a tool call shows how it went. A running one is cyan and a failed one red, as a block or
 * ("outline") only a border. One that worked is plain ("quiet"), or green as those are. A stored
 * "fill", the default before "quiet", is no longer a choice, so it becomes the default.
 */
export const TOOL_STYLES = ["quiet", "block", "outline"] as const;
export type ToolStyle = (typeof TOOL_STYLES)[number];
/** How the user's own messages show: filled with the accent, or outlined in it. */
export const USER_STYLES = ["bubble", "outline"] as const;
export type UserStyle = (typeof USER_STYLES)[number];
/** Square, the frame's own look, or round boxes on the page (styles/corners.css). */
export const CORNERS = ["square", "round"] as const;
export type Corners = (typeof CORNERS)[number];

export interface Prefs {
  theme: Theme;
  /** Ids from themes.ts: the palette for each mode, and the accent both use. */
  lightPalette: string;
  darkPalette: string;
  accent: string;
  toolStyle: ToolStyle;
  userStyle: UserStyle;
  /** Whether the backgrounds lean toward the accent (`themeTokens`). */
  tinted: boolean;
  corners: Corners;
  /** In rem. */
  chatWidth: number;
  leftOpen: boolean;
  rightOpen: boolean;
  /** In rem: each sidebar's width while expanded. */
  leftWidth: number;
  rightWidth: number;
  rightTab: RightTab;
  /** The keys of the chat list's folded groups (`chat-groups.ts`). */
  collapsed: string[];
  /**
   * Shares of the team page's lower half (team-dividers.tsx): Chat, Tasks and Events side by
   * side; on a narrower page, Chat and the column beside it, and Tasks and Events in that column.
   */
  teamColumns: number[];
  teamSide: number[];
  teamStack: number[];
  /** The most of the team page's height the timeline takes, as a share. */
  teamTimeline: number;
  /** In rem: how wide the timeline's column of agent names is. */
  teamLabels: number;
}

export const CHAT_WIDTH = { min: 36, max: 96, step: 4 } as const;
/** In rem: how narrow and wide dragging an expanded sidebar's edge can make it. */
export const SIDEBAR_WIDTH = { left: { min: 12, max: 32 }, right: { min: 16, max: 48 } } as const;
export type Side = keyof typeof SIDEBAR_WIDTH;

/** The team page's panes that share a row or a column, and the CSS variables app.css reads. */
export const TEAM_SPLITS = { teamColumns: "team-cols", teamSide: "team-side", teamStack: "team-stack" } as const;
export type TeamSplit = keyof typeof TEAM_SPLITS;
/** How small and big dragging the divider under the team page's timeline can make it, as a share. */
export const TEAM_TIMELINE = { min: 0.1, max: 0.85 } as const;

/** In rem: how narrow and wide dragging the edge of the timeline's agent names can make them. */
export const TEAM_LABELS = { min: 8, max: 28 } as const;

/** `rem` held to the names' bounds, to a hundredth of a rem. */
export function clampTeamLabels(rem: number): number {
  return Math.min(TEAM_LABELS.max, Math.max(TEAM_LABELS.min, Math.round(rem * 100) / 100));
}

/** `share` held to the timeline's bounds, to a thousandth. */
export function clampTeamTimeline(share: number): number {
  return Math.min(TEAM_TIMELINE.max, Math.max(TEAM_TIMELINE.min, Math.round(share * 1000) / 1000));
}

/** `rem` held to the side's bounds, to a hundredth of a rem. */
export function clampSidebarWidth(side: Side, rem: number): number {
  const { min, max } = SIDEBAR_WIDTH[side];
  return Math.min(max, Math.max(min, Math.round(rem * 100) / 100));
}

const DEFAULTS: Prefs = {
  theme: "system",
  lightPalette: DEFAULT_LIGHT,
  darkPalette: DEFAULT_DARK,
  accent: DEFAULT_ACCENT,
  toolStyle: "quiet",
  userStyle: "bubble",
  tinted: true,
  corners: "square",
  chatWidth: 48,
  leftOpen: true,
  rightOpen: false,
  leftWidth: 18,
  rightWidth: 24,
  rightTab: "config",
  collapsed: ["archived"],
  // Mirrors app.css's defaults.
  teamColumns: [0.417, 0.25, 0.333],
  teamSide: [0.6, 0.4],
  teamStack: [0.5, 0.5],
  teamTimeline: 0.42,
  teamLabels: 13,
};

const STORAGE_KEY = "director.prefs";
/** Below this the sidebars overlay the page, so they start collapsed. Mirrors app.css. */
const NARROW = "(max-width: 719.98px)";
const PREFERS_DARK = "(prefers-color-scheme: dark)";

export function isNarrow(): boolean {
  return typeof window !== "undefined" && window.matchMedia(NARROW).matches;
}

function isTheme(value: unknown): value is Theme {
  return value === "system" || value === "light" || value === "dark";
}

function isRightTab(value: unknown): value is RightTab {
  return RIGHT_TABS.some((tab) => tab === value);
}

function isToolStyle(value: unknown): value is ToolStyle {
  return TOOL_STYLES.some((style) => style === value);
}

function isUserStyle(value: unknown): value is UserStyle {
  return USER_STYLES.some((style) => style === value);
}

function isCorners(value: unknown): value is Corners {
  return CORNERS.some((corners) => corners === value);
}

function isKeys(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((key) => typeof key === "string");
}

function isPalette(mode: ThemeMode, value: unknown): value is string {
  return PALETTES.some((palette) => palette.mode === mode && palette.id === value);
}

function isAccent(value: unknown): value is string {
  return ACCENTS.some((accent) => accent.id === value);
}

function isSidebarWidth(side: Side, value: unknown): value is number {
  return typeof value === "number" && value >= SIDEBAR_WIDTH[side].min && value <= SIDEBAR_WIDTH[side].max;
}

/** Each field of whatever storage held, or its default when absent or of the wrong type. */
function parse(text: string | null): Prefs {
  let raw: unknown = null;
  try {
    raw = text === null ? null : JSON.parse(text);
  } catch {
    // Corrupt JSON: use the defaults.
  }
  const stored: Record<string, unknown> = typeof raw === "object" && raw !== null ? { ...raw } : {};
  const {
    theme,
    lightPalette,
    darkPalette,
    accent,
    toolStyle,
    userStyle,
    tinted,
    corners,
    chatWidth,
    leftOpen,
    rightOpen,
    leftWidth,
    rightWidth,
    rightTab,
    collapsed,
    teamColumns,
    teamSide,
    teamStack,
    teamTimeline,
    teamLabels,
  } = stored;
  return {
    theme: isTheme(theme) ? theme : DEFAULTS.theme,
    lightPalette: isPalette("light", lightPalette) ? lightPalette : DEFAULTS.lightPalette,
    darkPalette: isPalette("dark", darkPalette) ? darkPalette : DEFAULTS.darkPalette,
    accent: isAccent(accent) ? accent : DEFAULTS.accent,
    toolStyle: isToolStyle(toolStyle) ? toolStyle : DEFAULTS.toolStyle,
    userStyle: isUserStyle(userStyle) ? userStyle : DEFAULTS.userStyle,
    tinted: typeof tinted === "boolean" ? tinted : DEFAULTS.tinted,
    corners: isCorners(corners) ? corners : DEFAULTS.corners,
    chatWidth:
      typeof chatWidth === "number" && chatWidth >= CHAT_WIDTH.min && chatWidth <= CHAT_WIDTH.max
        ? chatWidth
        : DEFAULTS.chatWidth,
    leftOpen: typeof leftOpen === "boolean" ? leftOpen : DEFAULTS.leftOpen,
    rightOpen: typeof rightOpen === "boolean" ? rightOpen : DEFAULTS.rightOpen,
    leftWidth: isSidebarWidth("left", leftWidth) ? leftWidth : DEFAULTS.leftWidth,
    rightWidth: isSidebarWidth("right", rightWidth) ? rightWidth : DEFAULTS.rightWidth,
    rightTab: isRightTab(rightTab) ? rightTab : DEFAULTS.rightTab,
    collapsed: isKeys(collapsed) ? collapsed : DEFAULTS.collapsed,
    teamColumns: readShares(teamColumns, DEFAULTS.teamColumns),
    teamSide: readShares(teamSide, DEFAULTS.teamSide),
    teamStack: readShares(teamStack, DEFAULTS.teamStack),
    teamTimeline:
      typeof teamTimeline === "number" && teamTimeline >= TEAM_TIMELINE.min && teamTimeline <= TEAM_TIMELINE.max
        ? teamTimeline
        : DEFAULTS.teamTimeline,
    teamLabels:
      typeof teamLabels === "number" && teamLabels >= TEAM_LABELS.min && teamLabels <= TEAM_LABELS.max
        ? teamLabels
        : DEFAULTS.teamLabels,
  };
}

function readStorage(): string | null {
  try {
    return window.localStorage.getItem(STORAGE_KEY);
  } catch {
    return null;
  }
}

function writeStorage(prefs: Prefs) {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Blocked or full: the preference lasts until the page closes.
  }
}

/** What storage holds, which the open flags under `current` may override on a narrow screen. */
let stored: Prefs = typeof window === "undefined" ? DEFAULTS : parse(readStorage());
let current: Prefs = narrowed(stored);
const listeners = new Set<() => void>();

function narrowed(prefs: Prefs): Prefs {
  return isNarrow() ? { ...prefs, leftOpen: false, rightOpen: false } : prefs;
}

/** The mode the page shows: the chosen one, or on "system" the device's. */
export function shownMode(theme: Theme): ThemeMode {
  if (theme !== "system") return theme;
  return window.matchMedia(PREFERS_DARK).matches ? "dark" : "light";
}

/**
 * Puts the theme's colour tokens, the style choices, the chat width, the sidebar widths and the
 * team page's shares on
 * <html>, where app.css reads them. (Set through the CSSOM, which the Content-Security-Policy allows, unlike a style
 * attribute.) Until this runs, app.css falls back to the browser's own Canvas colours, and its
 * defaults stand in for the style choices.
 */
function apply(prefs: Prefs) {
  const mode = shownMode(prefs.theme);
  const id = mode === "light" ? prefs.lightPalette : prefs.darkPalette;
  // parse() only keeps ids that exist, and the defaults exist.
  const palette = PALETTES.find((p) => p.mode === mode && p.id === id);
  const accent = ACCENTS.find((a) => a.id === prefs.accent);
  if (palette === undefined || accent === undefined) throw new Error(`Unknown theme ${mode}/${id}/${prefs.accent}`);
  const root = document.documentElement;
  root.style.colorScheme = mode;
  for (const [name, value] of Object.entries(themeTokens(palette, accent, prefs.tinted))) {
    root.style.setProperty(`--${name}`, value);
  }
  root.dataset.toolStyle = prefs.toolStyle;
  root.dataset.userStyle = prefs.userStyle;
  root.dataset.corners = prefs.corners;
  root.style.setProperty("--chat-width", `${prefs.chatWidth}rem`);
  previewSidebarWidth("left", prefs.leftWidth);
  previewSidebarWidth("right", prefs.rightWidth);
  for (const split of Object.keys(TEAM_SPLITS) as TeamSplit[]) previewTeamShares(split, prefs[split]);
  previewTeamTimeline(prefs.teamTimeline);
  previewTeamLabels(prefs.teamLabels);
}

/**
 * Shows an expanded sidebar `rem` wide without storing it or re-rendering, while its edge is
 * dragged; `setPrefs` stores the width the drag ends on.
 */
export function previewSidebarWidth(side: Side, rem: number) {
  document.documentElement.style.setProperty(`--${side}-open-w`, `${rem}rem`);
}

/**
 * Shows the team page's panes in `shares` without storing them, as `previewSidebarWidth` does. In
 * thousandths: grid tracks whose fr add up to under 1, as rounded shares can, leave a gap.
 */
export function previewTeamShares(split: TeamSplit, shares: readonly number[]) {
  shares.forEach((share, at) => {
    document.documentElement.style.setProperty(`--${TEAM_SPLITS[split]}-${at + 1}`, `${Math.round(share * 1000)}fr`);
  });
}

/** Shows the team page's timeline taking at most `share` of it, without storing it. */
export function previewTeamTimeline(share: number) {
  document.documentElement.style.setProperty("--team-timeline-h", `${Math.round(share * 1000) / 10}%`);
}

/** Shows the timeline's agent names `rem` wide, without storing it. */
export function previewTeamLabels(rem: number) {
  document.documentElement.style.setProperty("--team-labels-w", `${rem}rem`);
}

// Runs when the app's first module loads, before React renders, so the right theme is in place
// for the first paint. (The build's prerender has no document.)
if (typeof document !== "undefined") {
  apply(current);
  // On "system", follow the device when it switches between light and dark.
  window.matchMedia(PREFERS_DARK).addEventListener("change", () => apply(current));
  // Crossing 720px changes the layout, as loading does (`narrowed`): narrowing closes both
  // sidebars, which would otherwise overlay the page and each other; widening brings back the
  // wide layout's.
  window.matchMedia(NARROW).addEventListener("change", () => {
    const { leftOpen, rightOpen } = stored;
    current = isNarrow() ? narrowed(current) : { ...current, leftOpen, rightOpen };
    for (const listener of listeners) listener();
  });
}

export function setPrefs(patch: Partial<Prefs>) {
  current = { ...current, ...patch };
  // Opening or closing a sidebar on a narrow screen isn't a choice about the wide layout, so
  // those two flags keep their stored values there.
  const { leftOpen, rightOpen } = stored;
  stored = { ...stored, ...patch };
  if (isNarrow()) stored = { ...stored, leftOpen, rightOpen };
  writeStorage(stored);
  apply(current);
  for (const listener of listeners) listener();
}

/** Expands the right sidebar on `tab`. Under 720px the sidebars overlay the page, so the left one closes. */
export function openRight(tab: RightTab) {
  setPrefs({ rightOpen: true, rightTab: tab, ...(isNarrow() ? { leftOpen: false } : {}) });
}

/** Expands the left sidebar, closing the right one under 720px as `openRight` does the left. */
export function openLeft() {
  setPrefs({ leftOpen: true, ...(isNarrow() ? { rightOpen: false } : {}) });
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function usePrefs(): Prefs {
  return useSyncExternalStore(
    subscribe,
    () => current,
    () => DEFAULTS,
  );
}
