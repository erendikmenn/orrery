import { type ExactJson, exactJson, memberOf, prettyJson, sourceOf } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { jsonObjectError } from "../datasets/json-input.ts";
import type { Evaluator, EvaluatorWrite } from "./queries.ts";

type Schemas = components["schemas"];
type JudgeConfig = Schemas["LlmJudgeConfig"];
type CodeConfig = Schemas["CodeEvaluatorConfig"];
type Role = Schemas["ChatMessageTemplate"]["role"];
type ResponseFormat = NonNullable<JudgeConfig["response_format"]>;

export type MessageDraft = { rowId: number; role: Role; content: string };

export type JudgeDraft = {
  messages: MessageDraft[];
  output_schema: string;
  comment_field: string;
  model: string;
  temperature: string;
  max_tokens: string;
  response_format: ResponseFormat;
  provider_credential_id: string;
};

export type CodeDraft = {
  source: string;
  timeout_seconds: string;
  memory_mb: string;
  feedback_keys: string;
  /** The keys as stored, which the field's text cannot always tell apart. */
  stored_keys: readonly string[];
};

export type DraftKind = "llm_judge" | "code";

/** What the form holds. Both kinds stay, so switching kind on a new form loses nothing. */
export type Draft = {
  name: string;
  description: string;
  kind: DraftKind;
  judge: JudgeDraft;
  code: CodeDraft;
};

/** A starting point: the shape of an output schema is not something to know by heart. */
const STARTER_SCHEMA = `{
  "type": "object",
  "properties": {
    "correct": { "type": "boolean", "description": "Whether the answer is correct" }
  }
}`;

let nextRowId = 0;

export function newMessage(role: Role = "user", content = ""): MessageDraft {
  nextRowId += 1;
  return { rowId: nextRowId, role, content };
}

export function emptyDraft(): Draft {
  return {
    name: "",
    description: "",
    kind: "llm_judge",
    judge: {
      messages: [newMessage()],
      output_schema: STARTER_SCHEMA,
      comment_field: "",
      model: "",
      temperature: "",
      max_tokens: "",
      response_format: "json_schema",
      provider_credential_id: "",
    },
    code: {
      source: "",
      timeout_seconds: "",
      memory_mb: "",
      feedback_keys: "",
      stored_keys: [],
    },
  };
}

const optional = (value: number | undefined): string => (value === undefined ? "" : String(value));

/** The exact text of a member of the stored config: numbers and key order as stored. */
function exactConfigMember(exact: ExactJson<Evaluator>, key: string): string | null {
  const config = memberOf(exact.root, "config");
  const value = config && memberOf(config, key);
  return value === undefined || value.kind === "null" ? null : sourceOf(exact.text, value);
}

/** The form's start from a stored evaluator. Null for a kind this form does not know. */
export function draftFromEvaluator(exact: ExactJson<Evaluator>): Draft | null {
  const { value } = exact;
  if (value.kind !== "llm_judge" && value.kind !== "code") {
    return null;
  }
  const draft = emptyDraft();
  draft.name = value.name;
  draft.description = value.description ?? "";
  draft.kind = value.kind;
  if (value.kind === "llm_judge") {
    const config = value.config as JudgeConfig;
    draft.judge = {
      messages: config.messages.map((message) => newMessage(message.role, message.content)),
      output_schema: prettyJson(exactConfigMember(exact, "output_schema") ?? "{}"),
      comment_field: config.comment_field ?? "",
      model: config.model,
      temperature: optional(config.temperature),
      max_tokens: optional(config.max_tokens),
      response_format: config.response_format ?? "json_schema",
      provider_credential_id: value.provider_credential_id ?? "",
    };
  } else {
    const config = value.config as CodeConfig;
    draft.code = {
      source: config.source,
      timeout_seconds: optional(config.timeout_seconds),
      memory_mb: optional(config.memory_mb),
      feedback_keys: (value.feedback_keys ?? []).join(", "),
      stored_keys: value.feedback_keys ?? [],
    };
  }
  return draft;
}

type DraftNumberField =
  "config.temperature" | "config.max_tokens" | "config.timeout_seconds" | "config.memory_mb";

/** Problems only the browser can see: text that cannot become JSON at all. */
export type DraftErrors = Partial<Record<DraftNumberField | "config.output_schema", string>>;

export type WriteResult = { ok: true; write: EvaluatorWrite } | { ok: false; errors: DraftErrors };

function readNumber(
  text: string,
  field: DraftNumberField,
  errors: DraftErrors,
  whole: boolean,
): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") {
    return undefined;
  }
  const number = Number(trimmed);
  if (!Number.isFinite(number)) {
    errors[field] = "Must be a number.";
    return undefined;
  }
  if (whole && !Number.isInteger(number)) {
    errors[field] = "Must be a whole number.";
    return undefined;
  }
  return number;
}

/**
 * The keys of the field's text: split on commas and new lines, except that a stored key
 * a split would change (the contract allows a comma in one) stays whole while it is
 * still written as it is stored.
 */
function splitKeys(text: string, stored: readonly string[]): string[] {
  const whole = stored
    .filter((key) => /[,\n]/.test(key) || key !== key.trim())
    .sort((left, right) => right.length - left.length);
  const keys: string[] = [];
  let rest = text;
  while (rest !== "") {
    const kept = whole.find(
      (key) => rest.startsWith(key) && /^\s*(?:[,\n]|$)/.test(rest.slice(key.length)),
    );
    const end = kept?.length ?? rest.search(/[,\n]|$/);
    const key = kept ?? rest.slice(0, end).trim();
    if (key !== "") {
      keys.push(key);
    }
    rest = rest.slice(end).replace(/^\s*[,\n] ?/, "");
  }
  return keys;
}

/** The body of a write, or what must be fixed first. The server checks everything else. */
export function writeFromDraft(draft: Draft): WriteResult {
  const errors: DraftErrors = {};
  const base = {
    name: draft.name.trim(),
    description: draft.description.trim() === "" ? null : draft.description.trim(),
    kind: draft.kind,
  };
  let write: EvaluatorWrite;
  if (draft.kind === "llm_judge") {
    const { judge } = draft;
    const schemaError = jsonObjectError(judge.output_schema);
    if (schemaError !== null) {
      errors["config.output_schema"] = schemaError;
    }
    const temperature = readNumber(judge.temperature, "config.temperature", errors, false);
    const maxTokens = readNumber(judge.max_tokens, "config.max_tokens", errors, true);
    write = {
      ...base,
      provider_credential_id:
        judge.provider_credential_id === "" ? undefined : judge.provider_credential_id,
      config: {
        messages: judge.messages.map(({ role, content }) => ({ role, content })),
        output_schema: exactJson<JudgeConfig["output_schema"]>(judge.output_schema.trim()),
        comment_field: judge.comment_field.trim() === "" ? undefined : judge.comment_field.trim(),
        model: judge.model.trim(),
        temperature,
        max_tokens: maxTokens,
        response_format: judge.response_format,
      } as JudgeConfig,
    };
  } else {
    const { code } = draft;
    const timeout = readNumber(code.timeout_seconds, "config.timeout_seconds", errors, true);
    const memory = readNumber(code.memory_mb, "config.memory_mb", errors, true);
    write = {
      ...base,
      config: { source: code.source, timeout_seconds: timeout, memory_mb: memory } as CodeConfig,
      feedback_keys: splitKeys(code.feedback_keys, code.stored_keys),
    };
  }
  return Object.keys(errors).length > 0 ? { ok: false, errors } : { ok: true, write };
}
