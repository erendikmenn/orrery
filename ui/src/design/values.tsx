import type { ReactNode } from "react";

import { MISSING, formatRelative, formatUntil } from "./format.ts";

/** Data: tokens, durations, costs, ids. */
export function MonoValue({
  children,
  className = "",
}: {
  children: ReactNode;
  /** Extra text for the value, such as its cut in a narrow cell. */
  className?: string;
}) {
  return <span className={`font-mono text-label ${className}`}>{children}</span>;
}

/** A relative time that carries the exact value of the API. */
export function TimeAgo({ value, now }: { value: string | null | undefined; now: number }) {
  if (value === null || value === undefined) {
    return <span>{MISSING}</span>;
  }
  return (
    <time dateTime={value} title={value}>
      {formatRelative(value, now)}
    </time>
  );
}

/** A time that can still be ahead, such as when a job may next run. */
export function TimeUntil({ value, now }: { value: string | null | undefined; now: number }) {
  if (value === null || value === undefined) {
    return <span>{MISSING}</span>;
  }
  return (
    <time dateTime={value} title={value}>
      {formatUntil(value, now)}
    </time>
  );
}
