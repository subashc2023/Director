import { useEffect, useRef, useState, type RefObject } from "react";

/** Longest preview, in characters, before the ellipsis. CSS also clamps it to three lines. */
const PREVIEW_CHARS = 120;

/** A user message, as the rail needs it. */
export interface RailMessage {
  id: number;
  text: string;
  /** Its label, for a long message the summarizer has labeled (`SessionState.summaries`). */
  summary: string | null;
}

/**
 * A short line per user message, stacked around the middle of the transcript's left side. A click
 * on a line scrolls its message to the top of `scroller` (smoothly, unless the device asks for
 * reduced motion) and marks that line, even where the transcript can't scroll that far; the
 * pointer or keyboard focus on a line shows the message's label, or its first words, beside it.
 * Once the transcript moves anywhere else, the line of the message being read is marked
 * (messageInView).
 *
 * Messages are found in `scroller` by their turn's `data-turn` attribute, which conversation.tsx
 * sets to the user message's id.
 */
export function MessageRail({
  messages,
  scroller,
}: {
  messages: RailMessage[];
  scroller: RefObject<HTMLDivElement | null>;
}) {
  const frame = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLElement>(null);
  const [reading, setReading] = useState<number | null>(null);
  /** The line whose preview shows, and its middle's distance from the rail's top. */
  const [peek, setPeek] = useState<{ id: number; top: number } | null>(null);
  /**
   * The line last clicked, `to` the scroll position its jump heads for, and `closest` the nearest
   * the transcript has come to it. The line stays marked while the transcript only nears `to`: a
   * move away is the reader scrolling, or the transcript following a reply.
   */
  const jumped = useRef<{ id: number; to: number; closest: number } | null>(null);

  useEffect(() => {
    const area = scroller.current;
    if (area === null) return;
    let pending = 0;
    const update = () => {
      pending = 0;
      const jump = jumped.current;
      if (jump !== null) {
        const distance = Math.abs(area.scrollTop - jump.to);
        // A pixel of slack, since positions are fractional on scaled displays.
        if (distance <= jump.closest + 1) {
          jump.closest = Math.min(jump.closest, distance);
          return;
        }
        jumped.current = null;
      }
      setReading(messageInView(area, messages));
    };
    const schedule = () => {
      if (pending === 0) pending = requestAnimationFrame(update);
    };
    update();
    area.addEventListener("scroll", schedule, { passive: true });
    const observer = new ResizeObserver(schedule);
    observer.observe(area);
    return () => {
      area.removeEventListener("scroll", schedule);
      observer.disconnect();
      cancelAnimationFrame(pending);
    };
  }, [scroller, messages]);

  // The preview is placed when it opens, so it goes when the lines move under it: the rail resizes
  // (a line was added, the window changed) or scrolls (onScroll below).
  const hasLines = messages.length > 0;
  useEffect(() => {
    const observer = new ResizeObserver(() => setPeek(null));
    for (const element of [frame.current, list.current]) if (element !== null) observer.observe(element);
    return () => observer.disconnect();
  }, [hasLines]);

  // With more lines than fit, the rail scrolls; the marked line stays in it. Set by hand, since
  // scrollIntoView would also scroll the page around the rail.
  useEffect(() => {
    const rail = list.current;
    const line = rail?.querySelector<HTMLElement>('[aria-current="location"]');
    if (rail === null || rail === undefined || line === null || line === undefined) return;
    if (line.offsetTop < rail.scrollTop) rail.scrollTop = line.offsetTop;
    else if (line.offsetTop + line.offsetHeight > rail.scrollTop + rail.clientHeight)
      rail.scrollTop = line.offsetTop + line.offsetHeight - rail.clientHeight;
  }, [reading]);

  function jump(id: number) {
    const area = scroller.current;
    if (area === null) return;
    const turn = area.querySelector<HTMLElement>(`[data-turn="${id}"]`);
    if (turn === null) return;
    // Where scrollIntoView({ block: "start" }) would leave the turn, worked out here: `jumped`
    // needs it, and scrollIntoView would also scroll the page around `area`.
    const top =
      area.scrollTop +
      turn.getBoundingClientRect().top -
      area.getBoundingClientRect().top -
      parseFloat(getComputedStyle(turn).scrollMarginTop);
    const to = Math.max(0, Math.min(top, area.scrollHeight - area.clientHeight));
    jumped.current = { id, to, closest: Math.abs(area.scrollTop - to) };
    setReading(id);
    const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    area.scrollTo({ top: to, behavior: still ? "auto" : "smooth" });
  }

  function show(id: number, line: HTMLElement) {
    const outer = frame.current;
    if (outer === null) return;
    const box = line.getBoundingClientRect();
    setPeek({ id, top: box.top + box.height / 2 - outer.getBoundingClientRect().top });
  }

  const hide = () => setPeek(null);

  if (!hasLines) return null;
  const peeked = peek === null ? undefined : messages.find((message) => message.id === peek.id);
  return (
    <div ref={frame} className="rail">
      <nav
        ref={list}
        aria-label="Your messages"
        onScroll={hide}
        onKeyDown={(event) => event.key === "Escape" && hide()}
      >
        {messages.map((message, index) => (
          <button
            key={message.id}
            type="button"
            className="rail-line"
            aria-label={`Message ${index + 1}: ${preview(message)}`}
            aria-current={message.id === reading ? "location" : undefined}
            onClick={() => jump(message.id)}
            onPointerEnter={(event) => event.pointerType !== "touch" && show(message.id, event.currentTarget)}
            onPointerLeave={hide}
            // A tap focuses the line too; only keyboard focus shows the preview, or it would stay.
            onFocus={(event) => event.currentTarget.matches(":focus-visible") && show(message.id, event.currentTarget)}
            onBlur={hide}
          />
        ))}
      </nav>
      {/* The line's label says the same to a screen reader. */}
      {peek !== null && peeked !== undefined && (
        <div className="rail-peek" style={{ top: peek.top }} aria-hidden="true">
          {preview(peeked)}
        </div>
      )}
    </div>
  );
}

/**
 * The message being read in `area`: the last one whose top has passed the reading line, a third
 * of the way down the view. Over the last two thirds of a view of scrolling the line slides down
 * to the view's bottom, so scrolling to the end passes every message on the last screen in turn,
 * not just the last. Null when there are none.
 */
function messageInView(area: HTMLElement, messages: RailMessage[]): number | null {
  const left = area.scrollHeight - area.clientHeight - area.scrollTop;
  const reached = area.getBoundingClientRect().top + Math.max(area.clientHeight / 3, area.clientHeight - left);
  let found = messages[0]?.id ?? null;
  for (const message of messages) {
    const turn = area.querySelector(`[data-turn="${message.id}"]`);
    if (turn === null || turn.getBoundingClientRect().top > reached) break;
    found = message.id;
  }
  return found;
}

/** What a line shows of its message: the label, or the first words. */
function preview(message: RailMessage): string {
  return firstWords(message.summary ?? message.text);
}

/** `text` on one line, cut to PREVIEW_CHARS characters (not UTF-16 units). */
function firstWords(text: string): string {
  const chars = Array.from(text.replace(/\s+/g, " ").trim());
  return chars.length <= PREVIEW_CHARS ? chars.join("") : `${chars.slice(0, PREVIEW_CHARS).join("").trimEnd()}…`;
}
