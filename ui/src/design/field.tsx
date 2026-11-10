import { type ComponentProps, type ReactNode, type RefObject, useId } from "react";

import { ApiError, describeError } from "../api/errors.ts";
import { StateView } from "./state-view.tsx";
import { MonoValue } from "./values.tsx";

/** A text input, select or date: 44 px tall, on panel, outlined in muted. */
export const FIELD_CONTROL =
  "h-11 w-full rounded-md border border-muted bg-panel px-3 text-body text-ink";

type TextFieldProps = Omit<ComponentProps<"input">, "className"> & {
  label: string;
  /** Why the server refused this field: section 4.6 of docs/ui.md. */
  error?: string | null;
  /** How to fill it in. Read with the field, and always on the page. */
  hint?: string;
  /** Data rather than prose: a key, a model, a date. */
  mono?: boolean;
  /** Extra text for the wrapper, such as its share of a row. */
  className?: string;
};

export function TextField({
  label,
  error,
  hint,
  mono = false,
  className,
  ref,
  ...props
}: TextFieldProps) {
  const errorId = useId();
  const hintId = useId();
  const describedBy = [hint ? hintId : null, error ? errorId : null].filter(Boolean).join(" ");
  return (
    <div className={`flex flex-col gap-1 ${className ?? ""}`}>
      <label className="flex flex-col gap-1 text-label text-muted">
        {label}
        <input
          ref={ref}
          {...props}
          aria-invalid={error ? true : undefined}
          aria-describedby={describedBy === "" ? undefined : describedBy}
          className={`${FIELD_CONTROL} ${mono ? "font-mono" : ""}`}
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

/** The message of a refusal that names `field`, for the control that shows it. */
export function fieldError(error: unknown, field: string): string | null {
  return error instanceof ApiError && error.field === field ? error.message : null;
}

/**
 * What a form shows when submitting it failed. A failure already marked on one of its
 * `fields` leaves only its request id here, which every error view shows: section 4.6.
 * It sits inside a form with 20 px of padding either side.
 */
export function FormFailure({
  error,
  fields = [],
  onRetry,
  focusOnRetry,
}: {
  error: unknown;
  fields?: string[];
  onRetry?: () => void;
  /** Try again goes away once pressed, so focus moves here first: section 2.6. */
  focusOnRetry?: RefObject<HTMLElement | null>;
}) {
  if (!error) {
    return null;
  }
  if (fields.some((field) => fieldError(error, field) !== null)) {
    const { requestId } = describeError(error);
    return requestId ? (
      <p className="text-muted">
        Request id <MonoValue>{requestId}</MonoValue>
      </p>
    ) : null;
  }
  return (
    <div className="-mx-5">
      <StateView
        kind="error"
        error={error}
        onRetry={
          onRetry &&
          (() => {
            focusOnRetry?.current?.focus();
            onRetry();
          })
        }
      />
    </div>
  );
}

type SelectFieldProps = Omit<ComponentProps<"select">, "className"> & {
  label: string;
  error?: string | null;
  /** Extra text for the wrapper, such as its share of a row. */
  className?: string;
};

/** A native select with its label and, when the server refused it, why. */
export function SelectField({ label, error, className, children, ...props }: SelectFieldProps) {
  const errorId = useId();
  return (
    <div className={`flex flex-col gap-1 ${className ?? ""}`}>
      <label className="flex flex-col gap-1 text-label text-muted">
        {label}
        <select
          {...props}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? errorId : undefined}
          className={FIELD_CONTROL}
        >
          {children}
        </select>
      </label>
      {error ? (
        <p id={errorId} role="alert" className="font-medium text-accent">
          {error}
        </p>
      ) : null}
    </div>
  );
}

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
