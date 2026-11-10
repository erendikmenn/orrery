import type { components } from "../api/schema.gen.ts";

type Schemas = components["schemas"];

export const DATASET_ID = "00000000-0000-4000-8000-0000000000d1";
export const EXAMPLE_ID = "00000000-0000-4000-8000-0000000000e1";

const AT = "2026-11-01T10:00:00.000000Z";

export function dataset(fields: Partial<Schemas["Dataset"]> = {}): Schemas["Dataset"] {
  return {
    id: DATASET_ID,
    name: "golden answers",
    description: null,
    data_type: "kv",
    metadata: {},
    latest_version: 3,
    example_count: 2,
    splits: ["base", "hard"],
    experiment_count: 1,
    created_at: AT,
    modified_at: AT,
    ...fields,
  };
}

let nextExample = 0;

export function example(fields: Partial<Schemas["Example"]> = {}): Schemas["Example"] {
  nextExample += 1;
  return {
    id: `00000000-0000-4000-8000-${String(nextExample + 0xe00).padStart(12, "0")}`,
    dataset_id: DATASET_ID,
    inputs: { question: `question ${nextExample}` },
    outputs: { answer: `answer ${nextExample}` },
    metadata: {},
    splits: ["base"],
    source_run_id: null,
    attachments: [],
    version: 3,
    created_at: AT,
    modified_at: AT,
    ...fields,
  };
}

export function page(
  items: Schemas["Example"][],
  at: number,
  next_cursor: string | null = null,
): Schemas["ExamplePage"] {
  return { items, version: at, next_cursor };
}

export function version(number: number, tags: string[] = []): Schemas["DatasetVersion"] {
  return { version: number, as_of: AT, tags };
}
