import { useEffect, useRef, useState, type RefObject } from "react";

/** Longest preview, in characters, before the ellipsis. CSS also clamps it to three lines. */
const PREVIEW_CHARS = 120;

/** A user message, as the rail needs it. */
export interface RailMessage {
  id: number;
  text: string;
}

/**
 * A short line per user message, stacked around the middle of the transcript's left side. A click
 * on a line scrolls its message to the top of `scroller`; the pointer or keyboard focus on a line
 * shows the message's first words beside it. The line of the message being read is marked: the
 * last one whose top has passed the upper third of the view, or the last of all once the
 * transcript is scrolled to its end.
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

  useEffect(() => {
    const area = scroller.current;
    if (area === null) return;
    let pending = 0;
    const update = () => {
      pending = 0;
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
    scroller.current?.querySelector(`[data-turn="${id}"]`)?.scrollIntoView({ block: "start" });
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
            aria-label={`Message ${index + 1}: ${firstWords(message.text)}`}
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
          {firstWords(peeked.text)}
        </div>
      )}
    </div>
  );
}

/** The message being read in `area`: see MessageRail. Null when there are none. */
function messageInView(area: HTMLElement, messages: RailMessage[]): number | null {
  if (area.scrollTop + area.clientHeight >= area.scrollHeight - 1) return messages.at(-1)?.id ?? null;
  const reached = area.getBoundingClientRect().top + area.clientHeight / 3;
  let found = messages[0]?.id ?? null;
  for (const message of messages) {
    const turn = area.querySelector(`[data-turn="${message.id}"]`);
    if (turn === null || turn.getBoundingClientRect().top > reached) break;
    found = message.id;
  }
  return found;
}

/** `text` on one line, cut to PREVIEW_CHARS characters (not UTF-16 units). */
function firstWords(text: string): string {
  const chars = Array.from(text.replace(/\s+/g, " ").trim());
  return chars.length <= PREVIEW_CHARS ? chars.join("") : `${chars.slice(0, PREVIEW_CHARS).join("").trimEnd()}…`;
}
