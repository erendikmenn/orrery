import type { ComponentProps } from "react";

type ButtonProps = ComponentProps<"button"> & {
  /**
   * The main action of its place, in `mark` instead of muted; the button that submits a
   * form is filled with it.
   */
  strong?: boolean;
  /**
   * What it does is already under way, or cannot be pressed until something is. Not
   * `disabled`: that would drop the focus of whoever pressed it to the body.
   */
  waiting?: boolean;
};

/**
 * A control labelled with a word: at least 44 px each way. Only the submit of a form has a
 * fill at rest. Hovered, the text of the others turns ink too: inside a hovered row the fill
 * alone is the row's own.
 */
export function Button({
  strong = false,
  waiting = false,
  className = "",
  onClick,
  "aria-disabled": ariaDisabled,
  ...props
}: ButtonProps) {
  const look =
    strong && props.type === "submit"
      ? "solid px-4 text-center not-aria-disabled:hover:underline aria-disabled:bg-hover"
      : `px-2.5 text-left not-aria-disabled:hover:bg-hover not-aria-disabled:hover:text-ink ${strong ? "text-mark" : "text-muted"}`;
  return (
    <button
      type="button"
      {...props}
      aria-disabled={waiting ? true : ariaDisabled}
      onClick={(event) => {
        if (waiting) {
          event.preventDefault();
        } else {
          onClick?.(event);
        }
      }}
      className={`min-h-11 min-w-11 rounded-md font-medium aria-disabled:cursor-default aria-disabled:text-muted ${look} ${className}`}
    />
  );
}

/** A link that stands on its own line, so it keeps the 44 px of any target. */
export const STANDALONE_LINK = "inline-flex min-h-11 min-w-11 items-center text-ink underline";
