export const ESTIMATE_NOTE = "Estimated from OpenRouter's price list";

/**
 * A small circled "i" for a price that is an estimate: Anthropic's and OpenAI's own lists don't
 * carry prices, so they are read from OpenRouter's. `pricedAs` is the OpenRouter entry used.
 * Drawn in the text colour, so it follows the theme.
 */
export function EstimateInfo({ pricedAs }: { pricedAs: string | null }) {
  const note = pricedAs === null ? ESTIMATE_NOTE : `${ESTIMATE_NOTE} (${pricedAs})`;
  return (
    <svg className="estimate" role="img" aria-label={note} viewBox="0 0 16 16" width="14" height="14">
      <title>{note}</title>
      <circle cx="8" cy="8" r="7" fill="none" stroke="currentColor" strokeWidth="1.5" />
      <circle cx="8" cy="4.6" r="1.1" fill="currentColor" />
      <path d="M8 7.2v4.4" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
    </svg>
  );
}
