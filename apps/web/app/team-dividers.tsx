import type { KeyboardEvent, PointerEvent } from "react";
import {
  clampTeamLabels,
  clampTeamTimeline,
  previewTeamLabels,
  previewTeamShares,
  previewTeamTimeline,
  setPrefs,
  TEAM_LABELS,
  TEAM_TIMELINE,
  type Prefs,
  type TeamSplit,
  usePrefs,
} from "./prefs";
import { moveDivider, remPx, sharesOf, startDrag } from "./split";

/**
 * The team page's dividers (routes/team.tsx), dragged as a sidebar's edge is: one under the
 * timeline sets how tall it gets, one beside its agent names sets how wide they are, and those
 * between the panes below share out the room. The
 * arrow keys move a focused divider a rem at a time, and Home and End as far as it goes. While
 * dragging, only the CSS changes; the sizes are stored when the drag ends. app.css shows the ones
 * the page's layout has, and none on a phone, where one panel shows at a time.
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

/**
 * The divider under the timeline. It sets the most of the page the timeline takes: a timeline
 * with fewer rows stays as tall as they are.
 */
export function TimelineDivider() {
  const share = usePrefs().teamTimeline;

  /** The timeline's height on screen and the page's, in px. */
  function measure(divider: HTMLElement) {
    const page = divider.closest(".team-page");
    const timeline = page?.querySelector(".team-timeline");
    if (page == null || timeline == null) throw new Error("No timeline above the divider");
    return { shown: timeline.getBoundingClientRect().height, page: page.getBoundingClientRect().height };
  }

  function onPointerDown(event: PointerEvent<HTMLDivElement>) {
    const { shown, page } = measure(event.currentTarget);
    let next = share;
    startDrag(
      event,
      "y",
      (dy) => {
        next = clampTeamTimeline((shown + dy) / page);
        previewTeamTimeline(next);
      },
      () => setPrefs({ teamTimeline: next }),
    );
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const step = keyStep(event.key, "y");
    if (step === null) return;
    event.preventDefault();
    const { shown, page } = measure(event.currentTarget);
    // From what shows: a short timeline is under its share.
    const from = Math.min(share, shown / page);
    setPrefs({ teamTimeline: clampTeamTimeline(from + step / page) });
  }

  return (
    <div
      role="separator"
      aria-orientation="horizontal"
      aria-label="Resize the timeline"
      aria-valuemin={Math.round(TEAM_TIMELINE.min * 100)}
      aria-valuemax={Math.round(TEAM_TIMELINE.max * 100)}
      aria-valuenow={Math.round(share * 100)}
      aria-valuetext={`${Math.round(share * 100)}%`}
      tabIndex={0}
      className="split split-timeline"
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
    />
  );
}

/** The divider at the right edge of the timeline's agent names: it sets how wide they are. */
export function LabelsDivider() {
  const width = usePrefs().teamLabels;

  function onPointerDown(event: PointerEvent<HTMLDivElement>) {
    let next = width;
    startDrag(
      event,
      "x",
      (dx) => {
        next = clampTeamLabels(width + dx / remPx());
        previewTeamLabels(next);
      },
      () => setPrefs({ teamLabels: next }),
    );
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const step = keyStep(event.key, "x");
    if (step === null) return;
    event.preventDefault();
    setPrefs({ teamLabels: clampTeamLabels(width + step / remPx()) });
  }

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize the agents' names"
      aria-valuemin={TEAM_LABELS.min}
      aria-valuemax={TEAM_LABELS.max}
      aria-valuenow={Math.round(width)}
      aria-valuetext={`${Math.round(width)} rem`}
      tabIndex={0}
      className="split split-labels"
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
    />
  );
}
