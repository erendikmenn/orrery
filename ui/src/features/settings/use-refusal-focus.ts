import { type RefObject, useEffect } from "react";

/**
 * On a phone the field a save was refused on can be far above Save, out of view: what is
 * wrong comes into view, and a marked field takes the focus. `refusals` counts the times
 * this page refused the form itself. docs/ui.md section 7.8.
 */
export function useRefusalFocus(
  form: RefObject<HTMLFormElement | null>,
  error: unknown,
  refusals: number,
): void {
  useEffect(() => {
    if (!error && refusals === 0) {
      return;
    }
    const refusal = form.current?.querySelector('[role="alert"]');
    refusal?.parentElement?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
    refusal?.scrollIntoView({ block: "nearest" });
  }, [form, error, refusals]);
}
