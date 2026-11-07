import type { ButtonHTMLAttributes } from "react";

/** A control labelled with a word: 44 px tall, no fill until hovered or pressed. */
export function Button({ className = "", ...props }: ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      type="button"
      {...props}
      className={`min-h-11 rounded-md px-2.5 text-left font-medium text-muted hover:bg-hover ${className}`}
    />
  );
}
