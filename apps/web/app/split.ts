import type { PointerEvent as ReactPointerEvent } from "react";

/**
 * Dividers that resize the panes beside them: a sidebar's edge (routes/shell.tsx) and the team
 * page's dividers (team-dividers.tsx). Panes that share a row or a column keep their sizes as
 * shares of it, so they keep their proportions as the window changes.
 */

/** In px, how big a rem is on this page. */
export function remPx(): number {
  return Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
}

/**
 * Follows a drag that starts on `event`'s divider: `move` gets how far the pointer has gone along
 * `axis`, in px, and `end` runs when it lets go. Meanwhile the page shows the resize cursor and
 * selects no text (`.shell[data-resizing]` in app.css), and the divider is lit (`[data-dragging]`).
 */
export function startDrag(
  event: ReactPointerEvent<HTMLElement>,
  axis: "x" | "y",
  move: (delta: number) => void,
  end: () => void,
) {
  const shell = event.currentTarget.closest<HTMLElement>(".shell");
  if (event.button !== 0 || shell === null) return;
  event.preventDefault();
  const divider = event.currentTarget;
  divider.setPointerCapture(event.pointerId);
  const from = axis === "x" ? event.clientX : event.clientY;
  shell.dataset.resizing = axis;
  divider.dataset.dragging = "";
  const onMove = (e: PointerEvent) => move((axis === "x" ? e.clientX : e.clientY) - from);
  const onEnd = () => {
    divider.removeEventListener("pointermove", onMove);
    divider.removeEventListener("pointerup", onEnd);
    divider.removeEventListener("pointercancel", onEnd);
    delete shell.dataset.resizing;
    delete divider.dataset.dragging;
    end();
  };
  divider.addEventListener("pointermove", onMove);
  divider.addEventListener("pointerup", onEnd);
  divider.addEventListener("pointercancel", onEnd);
}

/**
 * `sizes` with `delta` moved across the divider after pane `at`: to that pane from the one after
 * it, or back when `delta` is negative. The other panes keep theirs, and neither of the two goes
 * under its `min`; with no room for both, nothing moves.
 */
export function moveDivider(sizes: readonly number[], at: number, delta: number, mins: readonly number[]): number[] {
  const before = sizes[at];
  const after = sizes[at + 1];
  if (before === undefined || after === undefined) throw new Error(`No divider after pane ${at}`);
  const low = mins[at] ?? 0;
  const high = before + after - (mins[at + 1] ?? 0);
  if (low > high) return [...sizes];
  const next = Math.min(high, Math.max(low, before + delta));
  return sizes.map((size, i) => (i === at ? next : i === at + 1 ? before + after - next : size));
}

/** `sizes` as shares of their sum, each to a thousandth. */
export function sharesOf(sizes: readonly number[]): number[] {
  const sum = sizes.reduce((total, size) => total + size, 0);
  return sizes.map((size) => Math.round((size / sum) * 1000) / 1000);
}

/** Shares as storage held them, if there are as many as in `fallback` and each is above 0. */
export function readShares(value: unknown, fallback: readonly number[]): number[] {
  const fits =
    Array.isArray(value) &&
    value.length === fallback.length &&
    value.every((share) => typeof share === "number" && Number.isFinite(share) && share > 0);
  return fits ? sharesOf(value) : [...fallback];
}
