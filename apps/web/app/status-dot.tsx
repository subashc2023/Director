import type { Dot } from "./status";

/** A status as a small square, in the tone and shape `status.ts` gives it; its words on hover. */
export function StatusDot({ dot }: { dot: Dot }) {
  return (
    <span
      className="dot"
      data-tone={dot.tone}
      data-shape={dot.shape}
      role="img"
      aria-label={dot.label}
      title={dot.label}
    />
  );
}
