import type { components } from "../../api/schema.gen.ts";
import {
  DEFAULT_RANGE,
  type RangeChoice,
  type TimeWindow,
  isRangeChoice,
  windowOf,
} from "../../design/time-range.tsx";
import { VERDICT_KEY, WANTED_FROM } from "../trace/verdict.ts";

export type RunFilter = components["schemas"]["RunFilter"];
export type SortField = components["schemas"]["RunSort"]["field"];
type RunStatus = components["schemas"]["RunStatus"];

const SORT_FIELDS: SortField[] = ["start_time", "latency_ms", "total_tokens", "total_cost", "name"];
const STATUSES: RunStatus[] = ["pending", "success", "error", "zombie"];

/** The filters of the Filters panel. All of them live in the URL. */
export type FilterFields = {
  run_type?: string;
  status?: RunStatus;
  latency_min?: number;
  latency_max?: number;
  tokens_min?: number;
  tokens_max?: number;
  cost_min?: number;
  cost_max?: number;
  tag?: string;
  metadata_key?: string;
  metadata_value?: string;
  feedback_key?: string;
  feedback_min?: number;
};

/** The search params of the Traces screen. A default is left out, so links stay short. */
export type TracesSearch = FilterFields & {
  view?: "runs";
  q?: string;
  errors?: true;
  /** Answers someone said were not what they wanted, or an evaluator scored as wrong. */
  unwanted?: true;
  range?: RangeChoice;
  from?: string;
  to?: string;
  sort?: SortField;
  dir?: "asc";
};

/** A hand-written `?q=48213` reaches here as a number, and it is still text. */
export function text(value: unknown): string | undefined {
  if (typeof value === "number") {
    return String(value);
  }
  return typeof value === "string" && value.trim() !== "" ? value : undefined;
}

/** A URL may hold a number as a number or as text. */
function number(value: unknown): number | undefined {
  const parsed = typeof value === "string" && value.trim() !== "" ? Number(value) : value;
  return typeof parsed === "number" && Number.isFinite(parsed) ? parsed : undefined;
}

const member = <Value>(list: readonly Value[], value: unknown): Value | undefined =>
  list.find((item) => item === value);

function withoutUndefined<Value extends object>(object: Value): Value {
  return Object.fromEntries(
    Object.entries(object).filter(([, value]) => value !== undefined),
  ) as Value;
}

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseFilterFields(raw: Record<string, unknown>): FilterFields {
  return withoutUndefined({
    run_type: text(raw.run_type),
    status: member(STATUSES, raw.status),
    latency_min: number(raw.latency_min),
    latency_max: number(raw.latency_max),
    tokens_min: number(raw.tokens_min),
    tokens_max: number(raw.tokens_max),
    cost_min: number(raw.cost_min),
    cost_max: number(raw.cost_max),
    tag: text(raw.tag),
    metadata_key: text(raw.metadata_key),
    metadata_value: text(raw.metadata_value),
    feedback_key: text(raw.feedback_key),
    feedback_min: number(raw.feedback_min),
  });
}

export function parseTracesSearch(raw: Record<string, unknown>): TracesSearch {
  const range = isRangeChoice(raw.range) && raw.range !== DEFAULT_RANGE ? raw.range : undefined;
  const sort = member(SORT_FIELDS, raw.sort);
  return withoutUndefined({
    ...parseFilterFields(raw),
    view: raw.view === "runs" ? ("runs" as const) : undefined,
    q: text(raw.q),
    errors: raw.errors === true || raw.errors === "true" ? (true as const) : undefined,
    unwanted: raw.unwanted === true || raw.unwanted === "true" ? (true as const) : undefined,
    range,
    from: range === "custom" ? text(raw.from) : undefined,
    to: range === "custom" ? text(raw.to) : undefined,
    sort: sort === "start_time" ? undefined : sort,
    dir: raw.dir === "asc" ? ("asc" as const) : undefined,
  });
}

function comparison(
  op: "gte" | "lte",
  field: "latency_ms" | "total_tokens" | "total_cost",
  value: number | undefined,
): RunFilter[] {
  return value === undefined ? [] : [{ op, field, value }];
}

/** To milliseconds. A latency in seconds such as 0.07 must not come back as 70.00000000000001. */
const seconds = (value: number | undefined) =>
  value === undefined ? undefined : Number((value * 1000).toFixed(3));

/** The contract's filter tree for what the page asks for, or null for nothing. */
export function buildFilter(search: TracesSearch): RunFilter | null {
  const filters: RunFilter[] = [];
  if (search.errors) {
    filters.push({ op: "eq", field: "status", value: "error" });
  }
  if (search.unwanted) {
    filters.push({ op: "feedback", key: VERDICT_KEY, score_op: "lt", score: WANTED_FROM });
  }
  if (search.status) {
    filters.push({ op: "eq", field: "status", value: search.status });
  }
  if (search.run_type) {
    filters.push({ op: "eq", field: "run_type", value: search.run_type });
  }
  filters.push(
    ...comparison("gte", "latency_ms", seconds(search.latency_min)),
    ...comparison("lte", "latency_ms", seconds(search.latency_max)),
    ...comparison("gte", "total_tokens", search.tokens_min),
    ...comparison("lte", "total_tokens", search.tokens_max),
    ...comparison("gte", "total_cost", search.cost_min),
    ...comparison("lte", "total_cost", search.cost_max),
  );
  if (search.tag) {
    filters.push({ op: "has_tag", tag: search.tag });
  }
  if (search.metadata_key) {
    filters.push({ op: "metadata", key: search.metadata_key, value: search.metadata_value });
  }
  if (search.feedback_key) {
    filters.push(
      search.feedback_min === undefined
        ? { op: "feedback", key: search.feedback_key }
        : {
            op: "feedback",
            key: search.feedback_key,
            score_op: "gte",
            score: search.feedback_min,
          },
    );
  }
  const [first, ...rest] = filters;
  if (first === undefined) {
    return null;
  }
  return rest.length === 0 ? first : { op: "and", filters };
}

/**
 * How many controls of the Filters panel are set. A metadata value without its key and a
 * score without its feedback key build no filter, so they do not count.
 */
export function panelFilterCount(search: TracesSearch): number {
  const { metadata_value, feedback_min, ...fields } = parseFilterFields(search);
  return (
    Object.keys(fields).length +
    (fields.metadata_key !== undefined && metadata_value !== undefined ? 1 : 0) +
    (fields.feedback_key !== undefined && feedback_min !== undefined ? 1 : 0)
  );
}

/** Whether anything narrows the rows beyond the time range. */
export const isNarrowed = (search: TracesSearch): boolean =>
  search.q !== undefined || buildFilter(search) !== null;

/** The same view with nothing narrowing it. */
export function withoutFilters(search: TracesSearch): TracesSearch {
  const { view, range, from, to, sort, dir } = search;
  return withoutUndefined({ view, range, from, to, sort, dir });
}

/** A preset ends at `now`, which is fixed when the query runs: pages of one query agree. */
export const timeWindow = (search: TracesSearch, now: number): TimeWindow =>
  windowOf({ range: search.range ?? DEFAULT_RANGE, from: search.from, to: search.to }, now);

/** Whether new traces can still appear in this range. */
export const endsAtNow = (search: TracesSearch): boolean => search.range !== "custom";
