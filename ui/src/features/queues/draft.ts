import type { Queue, QueueWrite, RubricItem } from "./queries.ts";

/** The contract's default and range for how long a reservation lasts. */
const DEFAULT_RESERVATION_SECONDS = 900;
const MAX_RESERVATION_SECONDS = 86_400;

/**
 * One rubric row. `value_descriptions` and `score_descriptions` have no control, but a
 * save replaces the whole queue, so a row carries them through unchanged, while it still
 * names the key they were written for.
 */
export type RubricRow = {
  /** Only tells rows apart on the page. */
  row: string;
  feedback_key: string;
  description: string;
  is_required: boolean;
  value_descriptions?: RubricItem["value_descriptions"];
  score_descriptions?: RubricItem["score_descriptions"];
  /** The key those descriptions belong to. */
  described_key?: string;
};

export type QueueDraft = {
  name: string;
  description: string;
  rubric_instructions: string;
  reservation_seconds: string;
  default_dataset_id: string;
  rubric: RubricRow[];
};

let nextRow = 0;

export function newRubricRow(): RubricRow {
  nextRow += 1;
  return { row: `row-${nextRow}`, feedback_key: "", description: "", is_required: false };
}

export function emptyDraft(): QueueDraft {
  return {
    name: "",
    description: "",
    rubric_instructions: "",
    reservation_seconds: String(DEFAULT_RESERVATION_SECONDS),
    default_dataset_id: "",
    rubric: [],
  };
}

export function draftFromQueue(queue: Queue): QueueDraft {
  return {
    name: queue.name,
    description: queue.description ?? "",
    rubric_instructions: queue.rubric_instructions ?? "",
    reservation_seconds: String(queue.reservation_seconds ?? DEFAULT_RESERVATION_SECONDS),
    default_dataset_id: queue.default_dataset_id ?? "",
    rubric: (queue.rubric_items ?? []).map((item) => ({
      ...newRubricRow(),
      feedback_key: item.feedback_key,
      description: item.description ?? "",
      is_required: item.is_required ?? false,
      value_descriptions: item.value_descriptions,
      score_descriptions: item.score_descriptions,
      described_key: item.feedback_key,
    })),
  };
}

export type QueueDraftErrors = {
  name?: string;
  reservation_seconds?: string;
  /** Per row, by its `row`. */
  rubric?: Record<string, string>;
};

export type QueueWriteResult =
  { ok: true; write: QueueWrite } | { ok: false; errors: QueueDraftErrors };

const orNull = (text: string): string | null => (text.trim() === "" ? null : text);

/** The body of a save, or what must be fixed first. The server checks everything else. */
export function writeFromDraft(draft: QueueDraft): QueueWriteResult {
  const errors: QueueDraftErrors = {};
  if (draft.name.trim() === "") {
    errors.name = "Enter a name.";
  }
  const seconds = Number(draft.reservation_seconds.trim());
  if (
    draft.reservation_seconds.trim() === "" ||
    !Number.isInteger(seconds) ||
    seconds < 1 ||
    seconds > MAX_RESERVATION_SECONDS
  ) {
    errors.reservation_seconds = `Enter a whole number of seconds from 1 to ${MAX_RESERVATION_SECONDS.toLocaleString("en-US")}.`;
  }
  const seen = new Set<string>();
  const rubric: Record<string, string> = {};
  for (const row of draft.rubric) {
    if (row.feedback_key === "") {
      rubric[row.row] = "Choose a feedback key.";
    } else if (seen.has(row.feedback_key)) {
      rubric[row.row] = "This key is already in the rubric.";
    }
    seen.add(row.feedback_key);
  }
  if (Object.keys(rubric).length > 0) {
    errors.rubric = rubric;
  }
  if (Object.keys(errors).length > 0) {
    return { ok: false, errors };
  }
  return {
    ok: true,
    write: {
      name: draft.name,
      description: orNull(draft.description),
      rubric_instructions: orNull(draft.rubric_instructions),
      reservation_seconds: seconds,
      default_dataset_id: draft.default_dataset_id === "" ? null : draft.default_dataset_id,
      rubric_items: draft.rubric.map((row) => ({
        feedback_key: row.feedback_key,
        description: orNull(row.description),
        ...(row.described_key === row.feedback_key
          ? {
              value_descriptions: row.value_descriptions,
              score_descriptions: row.score_descriptions,
            }
          : {}),
        is_required: row.is_required,
      })),
    },
  };
}
