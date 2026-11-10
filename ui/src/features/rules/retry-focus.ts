import { useCallback, useEffect, useRef } from "react";

const CONTROL = "a[href], button, select, input, textarea";

/** The first control inside `region`, or the region itself, which then needs tabIndex -1. */
export function firstControl(region: HTMLElement | null): HTMLElement | null {
  return region?.querySelector<HTMLElement>(CONTROL) ?? region;
}

/**
 * Try again goes away once pressed, and a control that goes away hands focus to one that
 * stays: section 2.6 of docs/ui.md. Once the retry has settled, focus moves to `target`,
 * but only if it was actually lost, so a Try again that is still there keeps it.
 */
export function useRetryFocus(settled: boolean, target: () => HTMLElement | null) {
  const pressed = useRef(false);
  useEffect(() => {
    if (!pressed.current || !settled) {
      return;
    }
    pressed.current = false;
    // The shared Try again hands a lost focus to the page's title when nothing named a
    // better place (design/state-view.tsx), and this hook names one.
    const active = document.activeElement;
    if (active === document.body || active === document.querySelector("main h1")) {
      target()?.focus();
    }
  });
  return useCallback(
    (retry: () => unknown) => () => {
      pressed.current = true;
      void retry();
    },
    [],
  );
}
