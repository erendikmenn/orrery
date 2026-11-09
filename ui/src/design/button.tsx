import type { ComponentProps } from "react";

type ButtonProps = ComponentProps<"button"> & {
  /** The main action of its place, in ink instead of muted. */
  strong?: boolean;
};

/**
 * A control labelled with a word: at least 44 px each way, no fill until hovered or pressed.
 * Hovered, its text turns ink too: inside a hovered row the fill alone is the row's own.
 */
export function Button({ strong = false, className = "", ...props }: ButtonProps) {
  return (
    <button
      type="button"
      {...props}
      className={`min-h-11 min-w-11 rounded-md px-2.5 text-left font-medium hover:bg-hover hover:text-ink ${strong ? "text-ink" : "text-muted"} ${className}`}
    />
  );
}

/** A link that stands on its own line, so it keeps the 44 px of any target. */
export const STANDALONE_LINK = "inline-flex min-h-11 items-center text-ink underline";
