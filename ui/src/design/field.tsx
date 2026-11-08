import type { ReactNode } from "react";

/** A text input or select of a form panel. */
export const FIELD = "h-11 w-full rounded-md border border-muted bg-panel px-3 text-body text-ink";

/** A control and the label that names it. */
export function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-label text-muted">
      {label}
      {children}
    </label>
  );
}
