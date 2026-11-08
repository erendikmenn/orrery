/** The value shown for anything missing. Null is never drawn as 0. docs/ui.md section 2.4. */
export const MISSING = "-";

const WHOLE = new Intl.NumberFormat("en-US");
const SECONDS = new Intl.NumberFormat("en-US", {
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

/** `8.42 s`. A positive duration that would round to zero says so. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) {
    return MISSING;
  }
  if (ms > 0 && ms < 5) {
    return "<0.01 s";
  }
  return `${SECONDS.format(ms / 1000)} s`;
}

/** `3,118` */
export function formatTokens(tokens: number | null | undefined): string {
  return tokens === null || tokens === undefined ? MISSING : WHOLE.format(tokens);
}

/** `$0.0021`. A positive cost that would round to zero says so. */
export function formatCost(usd: number | null | undefined): string {
  if (usd === null || usd === undefined) {
    return MISSING;
  }
  if (usd > 0 && usd < 0.00005) {
    return "<$0.0001";
  }
  return `$${usd.toFixed(4)}`;
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** `2 min ago`, from a timestamp of the API. */
export function formatRelative(timestamp: string, now: number): string {
  const then = Date.parse(timestamp);
  if (Number.isNaN(then)) {
    return MISSING;
  }
  const age = now - then;
  if (age < MINUTE) {
    return "just now";
  }
  if (age < HOUR) {
    return `${Math.floor(age / MINUTE)} min ago`;
  }
  if (age < DAY) {
    return `${Math.floor(age / HOUR)} h ago`;
  }
  return `${WHOLE.format(Math.floor(age / DAY))} d ago`;
}

/** `in 5 min`, for a time still ahead. One already past reads as `formatRelative` does. */
export function formatUntil(timestamp: string, now: number): string {
  const ahead = Date.parse(timestamp) - now;
  if (Number.isNaN(ahead) || ahead <= 0) {
    return formatRelative(timestamp, now);
  }
  if (ahead < MINUTE) {
    return "in under a minute";
  }
  if (ahead < HOUR) {
    return `in ${Math.floor(ahead / MINUTE)} min`;
  }
  if (ahead < DAY) {
    return `in ${Math.floor(ahead / HOUR)} h`;
  }
  return `in ${WHOLE.format(Math.floor(ahead / DAY))} d`;
}
