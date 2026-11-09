import type { ReactNode } from "react";

/** A text input or select of a form panel. */
export const FIELD =
  "h-11 w-full rounded-md border border-muted bg-panel px-3 text-body text-ink aria-invalid:border-2 aria-invalid:border-accent";

/** A control and the label that names it. */
export function Field({
  label,
  required = false,
  children,
}: {
  label: string;
  /** Shown to the eye. The control itself says so with `aria-required`. */
  required?: boolean;
  children: ReactNode;
}) {
  return (
    <label className="flex flex-col gap-1 text-label text-muted">
      <span>
        {label}
        {required ? <span aria-hidden="true"> (required)</span> : null}
      </span>
      {children}
    </label>
  );
}
