import type { components } from "../api/schema.gen.ts";
import { run } from "./fixtures.ts";

type Schemas = components["schemas"];

export const QUEUE_ID = "00000000-0000-4000-8000-0000000000a9";
export const ITEM_ID = "00000000-0000-4000-8000-0000000000b9";
export const OTHER_ITEM_ID = "00000000-0000-4000-8000-0000000000ba";
export const RUN_ID = "00000000-0000-4000-8000-0000000000c9";
export const TRACE_ID = "00000000-0000-4000-8000-0000000000d9";
export const QUEUE_PROJECT_ID = "00000000-0000-4000-8000-0000000000e9";

const AT = "2026-11-01T00:00:00.000000Z";

export function queue(
  fields: Partial<Schemas["AnnotationQueue"]> = {},
): Schemas["AnnotationQueue"] {
  return {
    id: QUEUE_ID,
    name: "support answers",
    description: null,
    rubric_instructions: null,
    rubric_items: [],
    default_dataset_id: null,
    reservation_seconds: 900,
    item_counts: { pending: 3, completed: 2, skipped: 1, reserved: 1 },
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

export function rubricItem(
  fields: Partial<Schemas["RubricItem"]> & { feedback_key: string },
): Schemas["RubricItem"] {
  return { is_required: false, ...fields };
}

export function feedbackConfig(
  key: string,
  config: Schemas["FeedbackConfig"]["config"],
): Schemas["FeedbackConfig"] {
  return {
    feedback_key: key,
    config,
    is_lower_score_better: false,
    created_at: AT,
    modified_at: AT,
  };
}

export function runItem(
  fields: Partial<Schemas["AnnotationQueueItem"]> = {},
): Schemas["AnnotationQueueItem"] {
  return {
    id: ITEM_ID,
    queue_id: QUEUE_ID,
    target_kind: "run",
    project_id: QUEUE_PROJECT_ID,
    run_id: RUN_ID,
    trace_id: TRACE_ID,
    run_start_time: AT,
    thread_id: null,
    status: "pending",
    added_at: AT,
    reviewed_at: null,
    reviewed_by: null,
    reserved_by: null,
    reserved_until: null,
    ...fields,
  };
}

export function threadItem(
  fields: Partial<Schemas["AnnotationQueueItem"]> = {},
): Schemas["AnnotationQueueItem"] {
  return runItem({
    target_kind: "thread",
    run_id: null,
    trace_id: null,
    run_start_time: null,
    thread_id: "support-thread-1",
    ...fields,
  });
}

export function runDetail(fields: Partial<Schemas["RunDetail"]> = {}): Schemas["RunDetail"] {
  return {
    ...run({
      id: RUN_ID,
      trace_id: TRACE_ID,
      project_id: QUEUE_PROJECT_ID,
      name: "answer the customer",
    }),
    inputs: { value: { question: "where is my order" }, offloaded: false },
    outputs: { value: { answer: "it shipped" }, offloaded: false },
    ...fields,
  };
}
