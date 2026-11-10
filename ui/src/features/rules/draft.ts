import {
  type ExactJson,
  type JsonNode,
  exactJson,
  memberOf,
  sourceOf,
} from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import {
  type FilterFields,
  type RunFilter,
  buildFilter,
  parseFilterFields,
} from "../traces/search.ts";
import type { Rule, RuleTargetKind, RuleWrite } from "./queries.ts";

type RunStatus = components["schemas"]["RunStatus"];

/** The contract's defaults, where a new form starts. */
const DEFAULT_SAMPLING = 1;
const DEFAULT_GRACE = 10;

const TARGET_KINDS: readonly string[] = ["project", "dataset", "experiment"];
const STATUSES: readonly string[] = ["pending", "success", "error", "zombie"];

export const isTargetKind = (value: string): value is RuleTargetKind =>
  TARGET_KINDS.includes(value);

/** What the form holds. Each kind of target keeps its pick, so switching loses nothing. */
export type RuleDraft = {
  name: string;
  evaluator_id: string;
  enabled: boolean;
  target_kind: RuleTargetKind;
  project_id: string;
  dataset_id: string;
  experiment_id: string;
  sampling_rate: string;
  grace_seconds: string;
  /** What the filter fields start from. */
  filter: FilterFields;
  /** A stored filter the fields cannot show, as stored, kept unless the user replaces it. */
  stored_filter: string | null;
};

export function emptyDraft(evaluatorId = ""): RuleDraft {
  return {
    name: "",
    evaluator_id: evaluatorId,
    enabled: true,
    target_kind: "project",
    project_id: "",
    dataset_id: "",
    experiment_id: "",
    sampling_rate: String(DEFAULT_SAMPLING),
    grace_seconds: String(DEFAULT_GRACE),
    filter: {},
    stored_filter: null,
  };
}

const COMPARED: Record<string, readonly [keyof FilterFields, keyof FilterFields]> = {
  latency_ms: ["latency_min", "latency_max"],
  total_tokens: ["tokens_min", "tokens_max"],
  total_cost: ["cost_min", "cost_max"],
};

/** One condition, written into the fields. False when the fields have no place for it. */
function readCondition(part: RunFilter, fields: Record<string, unknown>): boolean {
  switch (part.op) {
    case "eq":
      if (part.field === "status" && STATUSES.includes(part.value as string)) {
        fields.status = part.value as RunStatus;
        return true;
      }
      if (part.field === "run_type" && typeof part.value === "string") {
        fields.run_type = part.value;
        return true;
      }
      return false;
    case "gte":
    case "lte": {
      const names = COMPARED[part.field];
      // The fields refuse a negative number, so saving could not leave one as it was.
      if (names === undefined || typeof part.value !== "number" || part.value < 0) {
        return false;
      }
      const name = part.op === "gte" ? names[0] : names[1];
      fields[name] = part.field === "latency_ms" ? part.value / 1000 : part.value;
      return true;
    }
    case "has_tag":
      fields.tag = part.tag;
      return true;
    case "metadata":
      fields.metadata_key = part.key;
      fields.metadata_value = part.value ?? undefined;
      return true;
    case "feedback":
      fields.feedback_key = part.key;
      fields.feedback_min = part.score ?? undefined;
      return true;
    default:
      return false;
  }
}

/** Key order and absent members do not make two filters different. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map(canonical);
  }
  if (typeof value === "object" && value !== null) {
    return Object.fromEntries(
      Object.entries(value)
        .filter(([, member]) => member !== null && member !== undefined)
        .sort(([left], [right]) => (left < right ? -1 : 1))
        .map(([key, member]) => [key, canonical(member)]),
    );
  }
  return value;
}

/** The values as their inputs hand them back to a save: a text input drops line breaks. */
function asControlsHold(fields: Record<string, unknown>): Record<string, unknown> {
  return Object.fromEntries(
    Object.entries(fields).map(([name, value]) => [
      name,
      typeof value === "string" ? value.replace(/[\r\n]/g, "") : value,
    ]),
  );
}

/**
 * The fields that write exactly this filter, or null if there are none: an `or`, a `not`,
 * or a condition the Traces panel has no control for. Built by writing the fields back,
 * so a filter is shown in the fields only when saving it leaves it as it was.
 */
export function fieldsFromFilter(filter: RunFilter): FilterFields | null {
  const parts = filter.op === "and" ? filter.filters : [filter];
  const fields: Record<string, unknown> = {};
  if (!parts.every((part) => readCondition(part, fields))) {
    return null;
  }
  const written = buildFilter(parseFilterFields(asControlsHold(fields)));
  return JSON.stringify(canonical(written)) === JSON.stringify(canonical(filter))
    ? (fields as FilterFields)
    : null;
}

/** Whether every number keeps its digits through JSON.parse: docs/ui.md section 4.7. */
function numbersSurviveParsing(node: JsonNode, text: string): boolean {
  switch (node.kind) {
    case "object":
      return node.members.every((member) => numbersSurviveParsing(member.value, text));
    case "array":
      return node.items.every((item) => numbersSurviveParsing(item, text));
    case "number": {
      const source = sourceOf(text, node);
      return String(Number(source)) === source;
    }
    default:
      return true;
  }
}

/** The form's start from a stored rule. */
export function draftFromRule(exact: ExactJson<Rule>): RuleDraft {
  const { value } = exact;
  const draft = emptyDraft(value.evaluator_id);
  draft.name = value.name;
  draft.enabled = value.enabled;
  draft.sampling_rate = String(value.sampling_rate);
  draft.grace_seconds = String(value.grace_seconds);
  if (isTargetKind(value.target_kind)) {
    draft.target_kind = value.target_kind;
  }
  if (value.target_kind === "experiment") {
    draft.experiment_id = value.project_id ?? "";
  } else {
    draft.project_id = value.project_id ?? "";
  }
  draft.dataset_id = value.dataset_id ?? "";

  const node = memberOf(exact.root, "filter");
  if (node !== undefined && node.kind !== "null" && value.filter) {
    const fields = numbersSurviveParsing(node, exact.text) ? fieldsFromFilter(value.filter) : null;
    if (fields === null) {
      draft.stored_filter = sourceOf(exact.text, node);
    } else {
      draft.filter = fields;
    }
  }
  return draft;
}

export type RuleDraftField =
  "evaluator_id" | "project_id" | "dataset_id" | "sampling_rate" | "grace_seconds";

/** Problems the browser can see: a pick not made, a number that is no number. */
export type RuleDraftErrors = Partial<Record<RuleDraftField, string>>;

export type RuleWriteResult =
  { ok: true; write: RuleWrite } | { ok: false; errors: RuleDraftErrors };

function readNumber(
  text: string,
  field: RuleDraftField,
  errors: RuleDraftErrors,
  whole: boolean,
): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") {
    errors[field] = "Enter a number.";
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

/** The target's project or dataset, by the kind chosen. The other one is sent empty. */
function targetIds(draft: RuleDraft, errors: RuleDraftErrors) {
  if (draft.target_kind === "dataset") {
    if (draft.dataset_id === "") {
      errors.dataset_id = "Choose a dataset.";
    }
    return { project_id: null, dataset_id: draft.dataset_id };
  }
  const project = draft.target_kind === "experiment" ? draft.experiment_id : draft.project_id;
  if (project === "") {
    errors.project_id = `Choose ${draft.target_kind === "experiment" ? "an experiment" : "a project"}.`;
  }
  return { project_id: project, dataset_id: null };
}

/** The body of a write, or what must be fixed first. The server checks everything else. */
export function writeFromDraft(draft: RuleDraft, fields: FilterFields): RuleWriteResult {
  const errors: RuleDraftErrors = {};
  if (draft.evaluator_id === "") {
    errors.evaluator_id = "Choose an evaluator.";
  }
  const ids = targetIds(draft, errors);
  const sampling = readNumber(draft.sampling_rate, "sampling_rate", errors, false);
  const grace = readNumber(draft.grace_seconds, "grace_seconds", errors, true);
  if (sampling === undefined || grace === undefined || Object.keys(errors).length > 0) {
    return { ok: false, errors };
  }
  return {
    ok: true,
    write: {
      name: draft.name.trim(),
      evaluator_id: draft.evaluator_id,
      enabled: draft.enabled,
      target_kind: draft.target_kind,
      ...ids,
      filter:
        draft.stored_filter === null
          ? buildFilter(fields)
          : exactJson<RunFilter>(draft.stored_filter),
      sampling_rate: sampling,
      grace_seconds: grace,
    },
  };
}
