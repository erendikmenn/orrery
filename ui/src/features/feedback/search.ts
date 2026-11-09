import type { components } from "../../api/schema.gen.ts";
import { text } from "../traces/search.ts";

export type FeedbackSource = components["schemas"]["FeedbackSourceType"];

const SOURCE_TYPES: Record<FeedbackSource, true> = { api: true, model: true, app: true };

/** Every source of the contract. */
export const SOURCES = Object.keys(SOURCE_TYPES) as FeedbackSource[];

/** The search params of the Feedback screen: docs/ui.md section 7.7. */
export type FeedbackSearch = { key?: string; source?: FeedbackSource };

const isSource = (value: unknown): value is FeedbackSource =>
  SOURCES.some((source) => source === value);

export function parseFeedbackSearch(raw: Record<string, unknown>): FeedbackSearch {
  // Every key is set, undefined included: the router lays this over the raw params.
  return {
    key: text(raw.key),
    source: isSource(raw.source) ? raw.source : undefined,
  };
}
