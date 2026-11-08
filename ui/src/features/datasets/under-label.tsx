import type { ReactNode } from "react";

/** Lines a button up with the fields beside it, whichever of them shows an error below. */
export function UnderLabel({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <span aria-hidden="true" className="invisible text-label">
        Label
      </span>
      {children}
    </div>
  );
}
