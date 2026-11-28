/** A weekly time: `days` is a bitmask (bit 0 Monday to bit 6 Sunday) and `minute` the minute of the day. */
export interface WeekTime {
  days: number;
  minute: number;
}

const DAY = 1440;
const ALL = 0b1111111;
const WEEKDAYS = 0b0011111;
const WEEKEND = 0b1100000;
const NAMES = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/** This device's offset from UTC as `Date.getTimezoneOffset` gives it: minutes to add to local time to get UTC. */
export function deviceOffset(at: Date = new Date()): number {
  return at.getTimezoneOffset();
}

/** Moves `time` by `delta` minutes, and its days with it when that crosses midnight, either way. */
function shifted({ days, minute }: WeekTime, delta: number): WeekTime {
  const total = minute + delta;
  const dayShift = Math.floor(total / DAY);
  const rotate = ((dayShift % 7) + 7) % 7;
  let moved = 0;
  for (let bit = 0; bit < 7; bit++) {
    if ((days & (1 << bit)) !== 0) moved |= 1 << ((bit + rotate) % 7);
  }
  return { days: moved, minute: ((total % DAY) + DAY) % DAY };
}

/** The UTC days and minute of a local time; `offset` is minutes as `deviceOffset` gives them. */
export function localToUtc(local: WeekTime, offset: number = deviceOffset()): WeekTime {
  return shifted(local, offset);
}

/** The local days and minute of a UTC time, the inverse of `localToUtc`. */
export function utcToLocal(utc: WeekTime, offset: number = deviceOffset()): WeekTime {
  return shifted(utc, -offset);
}

/** "Every day", "Weekdays", "Weekends", or the days: "Mon, Wed, Fri". */
export function daysLabel(days: number): string {
  if (days === ALL) return "Every day";
  if (days === WEEKDAYS) return "Weekdays";
  if (days === WEEKEND) return "Weekends";
  return NAMES.filter((_, bit) => (days & (1 << bit)) !== 0).join(", ");
}

/** "02:00": a minute of the day as a time input holds it. */
export function clock(minute: number): string {
  return `${String(Math.floor(minute / 60)).padStart(2, "0")}:${String(minute % 60).padStart(2, "0")}`;
}

/** The minute of the day of an "HH:MM" time input value, or null when it is empty or not a time. */
export function parseClock(value: string): number | null {
  const match = /^(\d{2}):(\d{2})$/.exec(value);
  if (match === null) return null;
  const minute = Number(match[1]) * 60 + Number(match[2]);
  return minute < DAY ? minute : null;
}

/** How many days `days` sets. */
export function dayCount(days: number): number {
  let count = 0;
  for (let bit = 0; bit < 7; bit++) if ((days & (1 << bit)) !== 0) count++;
  return count;
}

/** Runs in a month, on average: the days a week × 52 weeks / 12 months. */
export function runsPerMonth(days: number): number {
  return (dayCount(days) * 52) / 12;
}

const until: [limit: number, unit: Intl.RelativeTimeFormatUnit, seconds: number][] = [
  [3600, "minute", 60],
  [86_400, "hour", 3600],
  [604_800, "day", 86_400],
];
const ahead = new Intl.RelativeTimeFormat("en", { numeric: "auto", style: "short" });

/** "in 5 min.", "in 3 hr.", "tomorrow", or the date from a week on: how far off a time (an ISO string) is. */
export function timeUntil(iso: string, now: number = Date.now()): string {
  const seconds = Math.round((new Date(iso).getTime() - now) / 1000);
  if (seconds < 60) return seconds <= 0 ? "now" : "in under a minute";
  for (const [limit, unit, size] of until) {
    if (seconds < limit) return ahead.format(Math.floor(seconds / size), unit);
  }
  return new Date(iso).toLocaleDateString();
}
