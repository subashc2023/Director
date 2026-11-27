/*
 * A tool call's arguments, for the chat's tool rows and the team page's events. No runtime
 * imports: Node's native type stripping loads this file for test/team.test.mjs.
 */

/** A tool call's arguments as name-value pairs; null when they aren't a JSON object. */
export function argPairs(args: string): [string, unknown][] | null {
  try {
    const value: unknown = JSON.parse(args);
    return typeof value === "object" && value !== null && !Array.isArray(value) ? Object.entries(value) : null;
  } catch {
    // The model's arguments may not be JSON: they show as written.
    return null;
  }
}

/**
 * A value in a line, without JSON's quotes, brackets and braces: a list's items one after another,
 * an object's as "key: value". Lists of objects part their items with ";". An empty list or object
 * is written as JSON writes it.
 */
function inline(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value !== "object" || value === null) return String(value);
  if (Array.isArray(value)) {
    if (value.length === 0) return "[]";
    return value.map(inline).join(value.some((item) => typeof item === "object" && item !== null) ? "; " : ", ");
  }
  const pairs = Object.entries(value);
  return pairs.length === 0 ? "{}" : pairs.map(([key, item]) => `${key}: ${inline(item)}`).join(", ");
}

/** An argument's value: a string as is; anything else as indented JSON when shown `whole`, else in a line. */
export function valueText(value: unknown, whole: boolean): string {
  if (typeof value === "string") return value;
  return whole ? JSON.stringify(value, null, 2) : inline(value);
}

/** What may be missing from the end of arguments cut short inside a string, an array or the object. */
const CUT_ENDS = ['"}', "}", '"]}', "]}", '"}]}', "}]}"];

/**
 * The arguments in one line, worded as the chat's tool rows word them: "to: worker, title: Draft".
 * One argument needs no name. The daemon cuts long arguments short, so text that doesn't parse is
 * tried again with its end closed, and then ends in "…"; anything else stays as written.
 */
export function argsLine(args: string): string {
  let pairs = argPairs(args);
  let cut = false;
  for (const end of pairs === null ? CUT_ENDS : []) {
    pairs = argPairs(args + end);
    if (pairs !== null) {
      cut = true;
      break;
    }
  }
  if (pairs === null) return args;
  const line = pairs.map(([key, value]) => (pairs.length > 1 ? `${key}: ` : "") + valueText(value, false)).join(", ");
  return cut ? `${line}…` : line;
}
