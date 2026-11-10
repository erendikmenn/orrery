import type { ItemStatus } from "./queries.ts";

/** The search params of the queue list: whether the form is open. */
export type QueuesSearch = { create?: true };

export function parseQueuesSearch(raw: Record<string, unknown>): QueuesSearch {
  return raw.create === true || raw.create === "true" ? { create: true } : {};
}

export const ITEM_STATUSES: readonly ItemStatus[] = ["pending", "completed", "skipped"];

/** The search params of a queue: which items it lists. */
export type QueueSearch = { status?: ItemStatus };

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseQueueSearch(raw: Record<string, unknown>): QueueSearch {
  const status = ITEM_STATUSES.find((value) => value === raw.status);
  return status === undefined ? {} : { status };
}
