import { type RefObject, useEffect, useRef } from "react";

import { describeError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { MonoValue } from "../../design/values.tsx";

/** A form opened by a button that goes away: the keyboard moves on to its first field. */
export function useFirstFieldFocus() {
  const form = useRef<HTMLFormElement>(null);
  useEffect(() => {
    form.current?.querySelector<HTMLElement>("input, select")?.focus();
  }, []);
  return form;
}

/** Says a write is on its way. Always there: a live region only speaks when its text changes. */
export function Sending({ pending }: { pending: boolean }) {
  return <output className="self-center text-muted">{pending ? "Sending ..." : null}</output>;
}

/**
 * A refusal appears above a form's buttons and pushes them down, so the button that holds
 * the keyboard is brought back into view: at phone width it can land under the fold.
 */
export function useSubmitStaysInView(
  button: RefObject<HTMLButtonElement | null>,
  failure: unknown,
) {
  useEffect(() => {
    if (failure && document.activeElement === button.current) {
      button.current?.scrollIntoView({ block: "nearest" });
    }
  }, [failure, button]);
}

/** Why a write did not land, where it was made, with Try again when that can help. */
export function Refusal({
  error,
  onRetry,
  id,
  lead,
}: {
  error: unknown;
  onRetry?: () => void;
  /** Names the message, for a field that points at it. */
  id?: string;
  /** What this failure holds up, said before why. */
  lead?: string;
}) {
  const { title, message, requestId, canRetry } = describeError(error);
  return (
    <div id={id} role="alert" className="flex flex-col gap-1 wrap-anywhere">
      {lead ? <p>{lead}</p> : null}
      <p className="font-medium text-accent">{title}</p>
      <p>{message}</p>
      {requestId ? (
        <p className="text-muted">
          Request id <MonoValue>{requestId}</MonoValue>
        </p>
      ) : null}
      {canRetry && onRetry ? (
        <div>
          <Button className="-ml-2.5" onClick={onRetry}>
            Try again
          </Button>
        </div>
      ) : null}
    </div>
  );
}
