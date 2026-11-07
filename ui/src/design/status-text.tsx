import type { components } from "../api/schema.gen.ts";

type RunStatus = components["schemas"]["RunStatus"];

type Status = {
  word: string;
  /** Whether the status needs a look. It is the word that says so, never the colour alone. */
  attention: boolean;
};

const WORDS: Record<RunStatus, Status> = {
  success: { word: "ok", attention: false },
  pending: { word: "running", attention: false },
  error: { word: "error", attention: true },
  zombie: { word: "zombie", attention: true },
};

/**
 * The word for a status: docs/ui.md section 2.7. A placeholder is a parent that has
 * not arrived. Its `pending` is not an observation, so it never reads as running. An
 * unknown value is shown as it came, so a new status cannot break a view.
 */
export function statusOf(status: string | null | undefined, placeholder = false): Status {
  if (placeholder) {
    return { word: "not received", attention: false };
  }
  if (status === null || status === undefined) {
    return { word: "unknown", attention: false };
  }
  return WORDS[status as RunStatus] ?? { word: status, attention: false };
}

export function StatusText({
  status,
  placeholder = false,
}: {
  status: string | null | undefined;
  placeholder?: boolean;
}) {
  const { word, attention } = statusOf(status, placeholder);
  return <span className={attention ? "font-medium text-accent" : "text-muted"}>{word}</span>;
}
