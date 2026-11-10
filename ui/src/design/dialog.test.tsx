import { act, fireEvent, render, screen } from "@testing-library/react";
import { type RefObject, StrictMode, useRef, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "../api/errors.ts";
import { ConfirmDialog, Dialog } from "./dialog.tsx";

function Opened({ children }: { children?: (close: () => void) => React.ReactNode }) {
  const [open, setOpen] = useState(true);
  return open ? (
    <Dialog title="Hello" onClose={() => setOpen(false)}>
      {children?.(() => setOpen(false))}
    </Dialog>
  ) : (
    <p>closed</p>
  );
}

afterEach(() => {
  vi.restoreAllMocks();
});

/** A browser queues the close event as a task, where happy-dom dispatches it at once. */
function queueCloseEventsAsBrowsersDo() {
  vi.spyOn(window.HTMLDialogElement.prototype, "close").mockImplementation(function close(
    this: HTMLDialogElement,
  ) {
    this.removeAttribute("open");
    setTimeout(() => this.dispatchEvent(new Event("close")));
  });
}

describe("Dialog", () => {
  it("opens modally, named by its title", () => {
    render(<Opened />);

    const dialog = screen.getByRole("dialog", { name: "Hello" });
    expect(dialog).toHaveProperty("open", true);
  });

  it("breaks a long unbroken name inside itself, so it never runs past the edge", () => {
    render(<Opened />);

    expect(screen.getByRole("dialog").className).toContain("wrap-anywhere");
  });

  it("tells its owner when the browser closes it, as Escape does", () => {
    render(<Opened />);

    act(() => (screen.getByRole("dialog") as HTMLDialogElement).close());

    expect(screen.getByText("closed")).toBeTruthy();
  });

  it("stays open through the second run of StrictMode's effect", async () => {
    queueCloseEventsAsBrowsersDo();
    render(
      <StrictMode>
        <Opened />
      </StrictMode>,
    );

    await act(() => new Promise((resolve) => setTimeout(resolve)));

    expect(screen.getByRole("dialog", { name: "Hello" })).toHaveProperty("open", true);
  });

  it("closes the element when its owner unmounts it", () => {
    render(<Opened>{(close) => <button onClick={close}>Done</button>}</Opened>);
    const dialog = screen.getByRole("dialog") as HTMLDialogElement;
    const closeSpy = vi.spyOn(dialog, "close");

    fireEvent.click(screen.getByText("Done"));

    expect(closeSpy).toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("hands focus to the given control when it closes", () => {
    function Page() {
      const [open, setOpen] = useState(true);
      const after: RefObject<HTMLButtonElement | null> = useRef(null);
      return (
        <>
          <button ref={after}>Stays</button>
          {open ? (
            <Dialog title="Hello" onClose={() => setOpen(false)} focusAfterClose={after}>
              <button onClick={() => setOpen(false)}>Done</button>
            </Dialog>
          ) : null}
        </>
      );
    }
    render(<Page />);
    screen.getByText("Done").focus();

    fireEvent.click(screen.getByText("Done"));

    expect(document.activeElement).toBe(screen.getByText("Stays"));
  });
});

describe("ConfirmDialog", () => {
  const props = {
    title: "Revoke it?",
    confirmLabel: "Revoke",
    busyLabel: "Revoking ...",
    busy: false,
    error: null as unknown,
    onConfirm: () => {},
    onClose: () => {},
  };

  it("is described by what it says, so a screen reader reads that with the title", () => {
    render(
      <ConfirmDialog {...props}>
        <p>This cannot be undone.</p>
      </ConfirmDialog>,
    );

    const describedBy = screen.getByRole("dialog").getAttribute("aria-describedby");
    expect(document.getElementById(describedBy as string)?.textContent).toBe(
      "This cannot be undone.",
    );
  });

  it("does nothing until confirmed, and offers Cancel first", () => {
    const onConfirm = vi.fn<() => void>();
    const onClose = vi.fn<() => void>();
    render(
      <ConfirmDialog {...props} onConfirm={onConfirm} onClose={onClose}>
        <p>Sure?</p>
      </ConfirmDialog>,
    );

    const buttons = screen.getAllByRole("button").map((button) => button.textContent);
    expect(buttons).toEqual(["Cancel", "Revoke"]);
    expect(onConfirm).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("can name the button that dismisses it when Cancel would mean the action", () => {
    render(
      <ConfirmDialog {...props} dismissLabel="Keep running">
        <p>Sure?</p>
      </ConfirmDialog>,
    );

    const buttons = screen.getAllByRole("button").map((button) => button.textContent);
    expect(buttons).toEqual(["Keep running", "Revoke"]);
  });

  it("does not confirm twice while it is busy", () => {
    const onConfirm = vi.fn<() => void>();
    render(
      <ConfirmDialog {...props} busy onConfirm={onConfirm}>
        <p>Sure?</p>
      </ConfirmDialog>,
    );

    const button = screen.getByRole("button", { name: "Revoking ..." });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    act(() => button.click());
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("cannot be cancelled or dismissed while it is busy", () => {
    const onClose = vi.fn<() => void>();
    render(
      <ConfirmDialog {...props} busy onClose={onClose}>
        <p>Sure?</p>
      </ConfirmDialog>,
    );
    const dialog = screen.getByRole("dialog") as HTMLDialogElement;
    const cancel = screen.getByRole("button", { name: "Cancel" });
    expect(cancel.getAttribute("aria-disabled")).toBe("true");

    fireEvent.click(cancel);
    const notPrevented = fireEvent(dialog, new Event("cancel", { cancelable: true }));
    act(() => dialog.close());

    expect(notPrevented).toBe(false);
    expect(onClose).not.toHaveBeenCalled();
    expect(dialog.open).toBe(true);
  });

  it("shows why it failed and offers Try again when that can help", () => {
    const onConfirm = vi.fn<() => void>();
    render(
      <ConfirmDialog
        {...props}
        error={new ApiError(500, "internal", "boom", "req-1")}
        onConfirm={onConfirm}
      >
        <p>Sure?</p>
      </ConfirmDialog>,
    );

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("boom");
    expect(alert.textContent).toContain("req-1");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("offers no Try again when nothing would change", () => {
    render(
      <ConfirmDialog {...props} error={new ApiError(404, "not_found", "gone")}>
        <p>Sure?</p>
      </ConfirmDialog>,
    );

    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });
});
