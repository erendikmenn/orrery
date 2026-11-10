import { CREDENTIAL_ID, EVALUATOR_ID } from "./evaluator-fixtures.ts";
import { DATASET_ID, EXAMPLE_ID } from "./dataset-fixtures.ts";
import type { components } from "../api/schema.gen.ts";

type Schemas = components["schemas"];

export const EXPERIMENT_ID = "00000000-0000-4000-8000-0000000000f1";
export const RUN_ID = "00000000-0000-4000-8000-0000000000f2";
export const TRACE_ID = "00000000-0000-4000-8000-0000000000f3";

const AT = "2026-11-01T00:00:00.000000Z";

export function aggregates(
  fields: Partial<Schemas["ExperimentAggregates"]> = {},
): Schemas["ExperimentAggregates"] {
  return {
    run_count: 4,
    error_count: 1,
    error_rate: 0.25,
    latency_p50_ms: 1500,
    latency_p99_ms: 2900,
    prompt_tokens: 100,
    completion_tokens: 20,
    total_tokens: 120,
    total_cost: 0.0042,
    feedback_stats: { correct: { n: 4, avg: 0.75 } },
    summary_feedback_stats: {},
    ...fields,
  };
}

export function sdkExperiment(fields: Partial<Schemas["Experiment"]> = {}): Schemas["Experiment"] {
  return {
    id: EXPERIMENT_ID,
    name: "nightly run",
    dataset_id: DATASET_ID,
    dataset_version: 3,
    runner: "sdk",
    status: "finished",
    start_time: AT,
    end_time: AT,
    metadata: {},
    repetitions: 1,
    evaluator_keys: ["correct"],
    planned_example_count: 5,
    example_count: 4,
    aggregates: aggregates(),
    progress: null,
    runner_config: null,
    ...fields,
  };
}

export function progress(
  fields: Partial<Schemas["ExperimentProgress"]> = {},
): Schemas["ExperimentProgress"] {
  const none = { queued: 0, leased: 0, succeeded: 0, failed: 0, cancelled: 0 };
  return {
    state: "running",
    stop_reason: null,
    planned_runs: 8,
    pending_runs: 3,
    targets: { ...none, queued: 2, leased: 1, succeeded: 2 },
    evaluations: { ...none, succeeded: 2, failed: 1 },
    finished_at: null,
    ...fields,
  };
}

export function runnerExperiment(
  fields: Partial<Schemas["Experiment"]> = {},
): Schemas["Experiment"] {
  return sdkExperiment({
    runner: "orrery",
    status: "running",
    end_time: null,
    progress: progress(),
    runner_config: {
      target: {
        kind: "chat_completion",
        provider_credential_id: CREDENTIAL_ID,
        model: "gpt-4o-mini",
        messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
      },
      evaluators: [
        {
          evaluator_id: EVALUATOR_ID,
          revision: 2,
          name: "correctness",
          feedback_keys: ["correct"],
        },
      ],
      splits: ["base"],
      repetitions: 1,
      max_concurrency: 10,
    },
    ...fields,
  });
}

export function comparisonRun(
  fields: Partial<Schemas["ComparisonRun"]> = {},
): Schemas["ComparisonRun"] {
  return {
    run_id: RUN_ID,
    trace_id: TRACE_ID,
    status: "success",
    start_time: AT,
    outputs_preview: '{"output":"forty-two"}',
    error_preview: null,
    latency_ms: 1500,
    total_tokens: 30,
    total_cost: 0.001,
    feedback: {
      correct: [
        {
          feedback_id: "00000000-0000-4000-8000-0000000000f4",
          score: 1,
          value: null,
          comment: null,
          truncated: false,
          source_run_id: null,
        },
      ],
    },
    ...fields,
  };
}

export function comparisonRow(
  runs: Schemas["ComparisonRun"][],
  fields: Partial<Schemas["ComparisonRow"]> = {},
): Schemas["ComparisonRow"] {
  return {
    example_id: EXAMPLE_ID,
    inputs_preview: '{"question":"what is six times seven"}',
    reference_outputs_preview: '{"answer":"42"}',
    results: { [EXPERIMENT_ID]: runs },
    ...fields,
  };
}

export function comparison(
  rows: Schemas["ComparisonRow"][],
  fields: Partial<Schemas["ExperimentComparison"]> = {},
): Schemas["ExperimentComparison"] {
  return {
    dataset_id: DATASET_ID,
    dataset_version: 3,
    experiments: [],
    rows,
    next_cursor: null,
    feedback_truncated: false,
    ...fields,
  };
}
