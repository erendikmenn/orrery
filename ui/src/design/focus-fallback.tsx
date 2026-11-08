import { type ReactNode, type RefObject, useLayoutEffect, useRef } from "react";

/**
 * Holds a control that can go away without being pressed, because a poll changed a state or
 * took a row off a list. If it had the focus, the focus moves to `to`: docs/ui.md section 2.6.
 * A layout effect's cleanup runs while the focused node is still in the document.
 */
export function FocusFallback({
  to,
  children,
}: {
  to: RefObject<HTMLElement | null>;
  children: ReactNode;
}) {
  const holder = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const element = holder.current;
    return () => {
      if (element?.contains(document.activeElement)) {
        // oxlint-disable-next-line react-hooks/exhaustive-deps -- wanted: decided when it goes
        to.current?.focus({ preventScroll: true });
      }
    };
  }, [to]);
  return (
    <span ref={holder} className="contents">
      {children}
    </span>
  );
}
