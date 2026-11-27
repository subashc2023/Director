import type { KeyboardEvent, PointerEvent } from "react";
import { previewTeamShares, setPrefs, type Prefs, type TeamSplit, usePrefs } from "./prefs";
import { moveDivider, remPx, sharesOf, startDrag } from "./split";

/**
 * The team page's dividers (routes/team.tsx), dragged as a sidebar's edge is: those between the
 * panes under the timeline share out the room. The arrow keys move a focused divider a rem at a
 * time, and Home and End as far as it goes. While dragging, only the CSS changes; the sizes are
 * stored when the drag ends. app.css shows the ones the page's layout has, and none on a phone,
 * where one panel shows at a time.
 */

/** Each split's panes, in order; their least sizes in rem, which app.css mirrors; and its axis. */
const SPLITS: Record<TeamSplit, { panes: readonly string[]; mins: readonly number[]; axis: "x" | "y" }> = {
  teamColumns: { panes: [".team-chat", ".team-tasks", ".team-events"], mins: [16, 10, 10], axis: "x" },
  teamSide: { panes: [".team-chat", ".team-tasks"], mins: [12, 12], axis: "x" },
  teamStack: { panes: [".team-tasks", ".team-events"], mins: [4, 4], axis: "y" },
};

/** Which keys move a divider on `axis`, and which way. */
function keyStep(key: string, axis: "x" | "y"): number | null {
  const [back, forth] = axis === "x" ? ["ArrowLeft", "ArrowRight"] : ["ArrowUp", "ArrowDown"];
  if (key === back) return -remPx();
  if (key === forth) return remPx();
  if (key === "Home") return -Infinity;
  if (key === "End") return Infinity;
  return null;
}

/** The divider after pane `at` of `split`, between it and the next. */
export function PaneDivider({ split, at, label }: { split: TeamSplit; at: number; label: string }) {
  const shares = usePrefs()[split];
  const { panes, mins, axis } = SPLITS[split];
  const store = (sizes: readonly number[]) => {
    const patch: Partial<Prefs> = {};
    patch[split] = sharesOf(sizes);
    setPrefs(patch);
  };

  /** The panes' sizes on screen, in px, and their least sizes. */
  function measure(divider: HTMLElement) {
    const sizes = panes.map((selector) => {
      const pane = divider.parentElement?.querySelector(`:scope > ${selector}`);
      if (pane == null) throw new Error(`No ${selector} beside the divider`);
      const box = pane.getBoundingClientRect();
      return axis === "x" ? box.width : box.height;
    });
    return { sizes, least: mins.map((rem) => rem * remPx()) };
  }

  function onPointerDown(event: PointerEvent<HTMLDivElement>) {
    const { sizes, least } = measure(event.currentTarget);
    let next = sizes;
    startDrag(
      event,
      axis,
      (delta) => {
        next = moveDivider(sizes, at, delta, least);
        previewTeamShares(split, sharesOf(next));
      },
      () => store(next),
    );
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const step = keyStep(event.key, axis);
    if (step === null) return;
    event.preventDefault();
    const { sizes, least } = measure(event.currentTarget);
    store(moveDivider(sizes, at, step, least));
  }

  // Where the divider is across its panes, in percent, as ARIA's window splitter has it.
  const position = Math.round(shares.slice(0, at + 1).reduce((total, share) => total + share, 0) * 100);
  return (
    <div
      role="separator"
      aria-orientation={axis === "x" ? "vertical" : "horizontal"}
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={position}
      tabIndex={0}
      className={`split split-${split}-${at}`}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
    />
  );
}
