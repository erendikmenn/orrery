import { act, fireEvent, render, screen } from "@testing-library/react";
import { type ReactNode, useLayoutEffect, useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "../api/errors.ts";
import { StaleNote, StateView } from "./state-view.tsx";
import { StatusText, statusOf } from "./status-text.tsx";
import { TimeAgo } from "./values.tsx";

afterEach(() => {
  vi.useRealTimers();
});

describe("statusOf", () => {
  it("gives every status of the contract its word", () => {
    expect(statusOf("success").word).toBe("ok");
    expect(statusOf("pending").word).toBe("running");
    expect(statusOf("error").word).toBe("error");
    expect(statusOf("zombie").word).toBe("zombie");
    expect(statusOf(null).word).toBe("unknown");
  });

  it("marks only failures for attention", () => {
    expect(statusOf("error").attention).toBe(true);
    expect(statusOf("zombie").attention).toBe(true);
    expect(statusOf("success").attention).toBe(false);
    expect(statusOf("pending").attention).toBe(false);
    expect(statusOf(null).attention).toBe(false);
  });

  it("never reads a placeholder as running", () => {
    expect(statusOf("pending", true)).toEqual({ word: "not received", attention: false });
  });

  it("shows a status it does not know as it came", () => {
    expect(statusOf("paused")).toEqual({ word: "paused", attention: false });
  });
});

describe("StatusText", () => {
  it("is a word, with the accent only on what needs a look", () => {
    render(<StatusText status="error" />);
    render(<StatusText status="success" />);

    expect(screen.getByText("error").className).toContain("text-accent");
    expect(screen.getByText("ok").className).not.toContain("text-accent");
  });
});

describe("TimeAgo", () => {
  it("carries the exact value of the API, microseconds included", () => {
    const value = "2026-11-07T11:57:59.123456Z";
    render(<TimeAgo value={value} now={Date.parse("2026-11-07T12:00:00Z")} />);

    expect(screen.getByText("2 min ago").getAttribute("datetime")).toBe(value);
  });

  it("shows a missing time as missing", () => {
    render(<TimeAgo value={null} now={0} />);

    expect(screen.getByText("-")).toBeDefined();
  });
});

describe("StateView", () => {
  it("says it is loading, and says more after five seconds", () => {
    vi.useFakeTimers();
    render(<StateView kind="loading" />);

    expect(screen.getByRole("status").textContent).toBe("Loading ...");

    act(() => {
      vi.advanceTimersByTime(5000);
    });
    expect(screen.getByRole("status").textContent).toContain("Still working");
  });

  it("says what is missing and the next step", () => {
    render(
      <StateView kind="empty" title="No runs yet">
        Send a trace first.
      </StateView>,
    );

    expect(screen.getByText("No runs yet")).toBeDefined();
    expect(screen.getByText("Send a trace first.")).toBeDefined();
  });

  it("shows the error with its request id and offers retry when it can help", () => {
    const onRetry = vi.fn<() => void>();
    render(
      <StateView
        kind="error"
        error={new ApiError(500, "internal", "it broke", "req-7")}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("alert").textContent).toContain("it broke");
    expect(screen.getByText("req-7")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("offers no retry when retrying cannot help", () => {
    render(
      <StateView
        kind="error"
        error={new ApiError(503, "unavailable", "no master key")}
        onRetry={() => {}}
      />,
    );

    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("Try again goes away", () => {
  const failure = new ApiError(500, "internal", "broken");
  const page = (content: ReactNode) => (
    <main>
      <h1 tabIndex={-1}>The page</h1>
      {content}
      <button type="button">Stays</button>
    </main>
  );
  const stale = (focusAfter?: () => HTMLElement | null) => (
    <StaleNote error={failure} onRetry={() => {}} focusAfter={focusAfter} />
  );
  const retry = () => screen.getByRole("button", { name: "Try again" });
  const stays = () => screen.getByRole("button", { name: "Stays" });

  function FocusesItself() {
    const input = useRef<HTMLInputElement>(null);
    useLayoutEffect(() => input.current?.focus(), []);
    return <input ref={input} aria-label="Fresh" />;
  }

  it("hands the keyboard to the page's title, without a named place", () => {
    const { rerender } = render(page(stale()));
    retry().focus();
    rerender(page(null));
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });

  it("hands the keyboard to the control that stays", () => {
    const { rerender } = render(page(stale(() => stays())));
    retry().focus();
    rerender(page(null));
    expect(document.activeElement).toBe(stays());
  });

  it("leaves the keyboard alone if it had moved on", () => {
    const { rerender } = render(page(stale(() => stays())));
    stays().focus();
    rerender(page(null));
    expect(document.activeElement).toBe(stays());
  });

  it("does not take the keyboard when it was on nothing", () => {
    const { rerender } = render(page(stale(() => stays())));
    rerender(page(null));
    expect(document.activeElement).toBe(document.body);
  });

  it("does not take the keyboard from what the new content focused", () => {
    const { rerender } = render(page(stale(() => stays())));
    retry().focus();
    rerender(page(<FocusesItself />));
    expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "Fresh" }));
  });

  it("works for the failure that replaces content too", () => {
    const failed = <StateView kind="error" error={failure} onRetry={() => {}} />;
    const { rerender } = render(page(failed));
    retry().focus();
    rerender(page(null));
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });
});

describe("StaleNote", () => {
  it("says that what stayed on screen may be out of date", () => {
    render(<StaleNote error={new ApiError(0, "no_response", "no answer")} />);

    // A role=alert speaks when it arrives, as a failure must: the note arrives with the failure.
    expect(screen.getByRole("alert").textContent).toContain("may be out of date");
  });

  it("shows the response's request id, when there is one", () => {
    render(<StaleNote error={new ApiError(500, "internal", "broken", "req-42")} />);

    expect(screen.getByText("req-42")).toBeTruthy();
    expect(screen.getByRole("alert").textContent).toContain("Request id req-42");
  });

  it("names no request id when the response had none", () => {
    render(<StaleNote error={new ApiError(0, "no_response", "no answer")} />);

    expect(screen.getByRole("alert").textContent).not.toContain("Request id");
  });
});
