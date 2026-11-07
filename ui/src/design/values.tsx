import type { ReactNode } from "react";

import { MISSING, formatRelative } from "./format.ts";

/** Data: tokens, durations, costs, ids. */
export function MonoValue({ children }: { children: ReactNode }) {
  return <span className="font-mono text-label">{children}</span>;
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
