import { type ComponentProps, useId } from "react";

type TextAreaFieldProps = Omit<ComponentProps<"textarea">, "className"> & {
  label: string;
  hint?: string;
  error?: string | null;
};

/** A labelled area for prose, in the sans of body text: JsonField is the one for JSON. */
export function TextAreaField({ label, hint, error, ...props }: TextAreaFieldProps) {
  const errorId = useId();
  const hintId = useId();
  const described = [hint ? hintId : null, error ? errorId : null].filter(Boolean).join(" ");
  return (
    <div className="flex flex-col gap-1">
      <label className="flex flex-col gap-1 text-label text-muted">
        {label}
        <textarea
          rows={3}
          {...props}
          aria-invalid={error ? true : undefined}
          aria-describedby={described || undefined}
          className="min-h-20 w-full resize-y rounded-md border border-muted bg-panel px-3 py-2 text-body text-ink"
        />
      </label>
      {hint ? (
        <p id={hintId} className="text-muted">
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
