import type { ReactNode } from "react";

/**
 * A note that is on the page before it has anything to say, because a live region only
 * speaks when text changes inside it. Empty, it takes no room. docs/ui.md section 2.6.
 */
export function LiveNote({
  className = "",
  children,
}: {
  className?: string;
  children: ReactNode;
}) {
  return <output className={children ? `block ${className}` : ""}>{children}</output>;
}
