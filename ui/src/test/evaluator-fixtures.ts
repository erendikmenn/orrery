import type { components } from "../api/schema.gen.ts";

type Schemas = components["schemas"];

export const EVALUATOR_ID = "00000000-0000-4000-8000-0000000000e1";
export const CREDENTIAL_ID = "00000000-0000-4000-8000-0000000000c1";
export const JOB_ID = "00000000-0000-4000-8000-0000000000b1";

const AT = "2026-11-01T00:00:00.000000Z";

export function credential(
  fields: Partial<Schemas["ProviderCredential"]> = {},
): Schemas["ProviderCredential"] {
  return {
    id: CREDENTIAL_ID,
    name: "openrouter main",
    provider: "openai_compatible",
    base_url: "https://openrouter.ai/api/v1",
    default_model: "gpt-4o-mini",
    extra_headers: {},
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

const JUDGE_CONFIG: Schemas["LlmJudgeConfig"] = {
  messages: [
    { role: "system", content: "You grade answers." },
    { role: "user", content: "Question: {{inputs.question}}" },
  ],
  output_schema: {
    type: "object",
    properties: {
      correct: { type: "boolean", description: "Whether it is correct" },
      reason: { type: "string" },
    },
  },
  comment_field: "reason",
  model: "gpt-4o-mini",
  temperature: 0,
  max_tokens: 256,
  response_format: "json_schema",
};

export function judge(fields: Partial<Schemas["Evaluator"]> = {}): Schemas["Evaluator"] {
  return {
    id: EVALUATOR_ID,
    name: "correctness",
    description: null,
    kind: "llm_judge",
    config: JUDGE_CONFIG,
    provider_credential_id: CREDENTIAL_ID,
    feedback_keys: ["correct"],
    revision: 3,
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

export function codeEvaluator(fields: Partial<Schemas["Evaluator"]> = {}): Schemas["Evaluator"] {
  return {
    id: EVALUATOR_ID,
    name: "word-count",
    description: null,
    kind: "code",
    config: {
      source: "def evaluate(run, example):\n    return {'key': 'words', 'score': 1}\n",
      timeout_seconds: 30,
      memory_mb: 512,
    },
    feedback_keys: ["words"],
    revision: 1,
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

export function revision(
  fields: Partial<Schemas["EvaluatorRevision"]> = {},
): Schemas["EvaluatorRevision"] {
  return {
    evaluator_id: EVALUATOR_ID,
    revision: 1,
    name: "correctness",
    kind: "llm_judge",
    config: {
      ...JUDGE_CONFIG,
      messages: [{ role: "user", content: "the first prompt" }],
      model: "older-model",
    },
    provider_credential_id: CREDENTIAL_ID,
    feedback_keys: ["correct"],
    created_at: AT,
    ...fields,
  };
}

export function rule(fields: Partial<Schemas["EvaluatorRule"]> = {}): Schemas["EvaluatorRule"] {
  return {
    id: "00000000-0000-4000-8000-0000000000d1",
    name: "score every run",
    evaluator_id: EVALUATOR_ID,
    enabled: true,
    target_kind: "project",
    sampling_rate: 0.5,
    grace_seconds: 10,
    watermark: AT,
    backfill: null,
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

export function job(fields: Partial<Schemas["Job"]> = {}): Schemas["Job"] {
  return {
    id: JOB_ID,
    workspace_id: "00000000-0000-4000-8000-00000000000a",
    kind: "evaluate_run",
    payload: {},
    status: "queued",
    priority: "interactive",
    attempts: 0,
    max_attempts: 3,
    run_after: AT,
    idempotency_key: "dry_run:k",
    usage: { prompt_tokens: 0, completion_tokens: 0, llm_calls: 0 },
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}
