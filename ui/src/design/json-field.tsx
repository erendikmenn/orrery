import { type ComponentProps, useId } from "react";

type JsonFieldProps = Omit<ComponentProps<"textarea">, "className"> & {
  label: string;
  /** What the field takes, or what happens to it. */
  hint?: string;
  error?: string | null;
};

/** A labelled mono text area, for JSON or a pasted document. docs/ui.md section 3.1. */
export function JsonField({ label, hint, error, ...props }: JsonFieldProps) {
  const errorId = useId();
  const hintId = useId();
  const described = [hint ? hintId : null, error ? errorId : null].filter(Boolean).join(" ");
  return (
    <div className="flex flex-col gap-1">
      <label className="flex flex-col gap-1 text-label text-muted">
        {label}
        <textarea
          rows={6}
          spellCheck={false}
          {...props}
          aria-invalid={error ? true : undefined}
          aria-describedby={described || undefined}
          className="min-h-24 w-full resize-y rounded-md border border-muted bg-panel px-3 py-2 font-mono text-label leading-[1.55] text-ink"
        />
      </label>
      {hint ? (
        <p id={hintId} className="text-label text-muted">
          {hint}
        </p>
      ) : null}
      {error ? (
        <p id={errorId} role="alert" className="font-medium text-accent">
          {error}
        </p>
      ) : null}
    </div>
  );
}
