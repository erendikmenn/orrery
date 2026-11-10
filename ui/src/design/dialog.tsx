import { type ReactNode, type RefObject, useId, useLayoutEffect, useRef } from "react";

import { Button } from "./button.tsx";
import { FormFailure } from "./field.tsx";

type DialogProps = {
  title: string;
  /** Runs when the dialog is dismissed: Escape, or its own Cancel or Close control. */
  onClose: () => void;
  /**
   * Where focus lands when the dialog goes away, if the control that opened it is gone.
   * Otherwise the browser returns focus to that control.
   */
  focusAfterClose?: RefObject<HTMLElement | null>;
  /** What the dialog started is still running: it cannot be dismissed. */
  busy?: boolean;
  /** The id of the text a screen reader should read with the title, such as a warning. */
  describedBy?: string;
  children: ReactNode;
};

/**
 * A modal dialog on the native element: the browser keeps focus inside it, answers Escape
 * and puts focus back when it closes. The caller mounts it to open and unmounts it to close.
 */
export function Dialog({
  title,
  onClose,
  focusAfterClose,
  busy = false,
  describedBy,
  children,
}: DialogProps) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  // A layout effect, so close() runs while the element is still in the document and
  // the browser can hand focus back.
  useLayoutEffect(() => {
    const dialog = ref.current;
    if (dialog && !dialog.open) {
      dialog.showModal();
    }
    return () => {
      dialog?.close();
      // oxlint-disable-next-line react-hooks/exhaustive-deps -- wanted: where focus goes is decided when it closes
      focusAfterClose?.current?.focus();
    };
  }, [focusAfterClose]);

  return (
    <dialog
      ref={ref}
      aria-labelledby={titleId}
      aria-describedby={describedBy}
      onCancel={(event) => {
        if (busy) {
          event.preventDefault();
        }
      }}
      onClose={(event) => {
        // The close event is queued. Under StrictMode's second run of the effect above, it
        // arrives from a close() that a showModal() has already undone.
        const dialog = event.currentTarget;
        if (dialog.open) {
          return;
        }
        if (busy) {
          // A browser lets a second Escape through whatever cancel says.
          dialog.showModal();
        } else {
          onClose();
        }
      }}
      className="m-auto w-[calc(100%-2rem)] max-w-md rounded-md border border-muted bg-panel p-5 wrap-anywhere text-ink"
    >
      <h2 id={titleId} className="mb-3 text-heading font-semibold">
        {title}
      </h2>
      {children}
    </dialog>
  );
}

type ConfirmDialogProps = {
  title: string;
  /** The word on the button that does it. */
  confirmLabel: string;
  /** The word while it is being done. */
  busyLabel: string;
  /** The word on the button that dismisses it, when "Cancel" would mean the action itself. */
  dismissLabel?: string;
  busy: boolean;
  /** Why it failed. The dialog stays open and offers Try again when that can help. */
  error: unknown;
  onConfirm: () => void;
  onClose: () => void;
  focusAfterClose?: RefObject<HTMLElement | null>;
  children: ReactNode;
};

/** Asks before something that cannot be undone. Cancel comes first, and takes the focus. */
export function ConfirmDialog({
  title,
  confirmLabel,
  busyLabel,
  dismissLabel = "Cancel",
  busy,
  error,
  onConfirm,
  onClose,
  focusAfterClose,
  children,
}: ConfirmDialogProps) {
  const descriptionId = useId();
  const confirmButton = useRef<HTMLButtonElement>(null);
  return (
    <Dialog
      title={title}
      onClose={onClose}
      focusAfterClose={focusAfterClose}
      busy={busy}
      describedBy={descriptionId}
    >
      <div id={descriptionId} className="flex flex-col gap-2">
        {children}
      </div>
      <FormFailure error={error} onRetry={onConfirm} focusOnRetry={confirmButton} />
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        <Button aria-disabled={busy} onClick={() => !busy && onClose()}>
          {dismissLabel}
        </Button>
        <Button
          ref={confirmButton}
          strong
          aria-disabled={busy}
          onClick={() => !busy && onConfirm()}
        >
          {busy ? busyLabel : confirmLabel}
        </Button>
      </div>
    </Dialog>
  );
}
