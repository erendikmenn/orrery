import type { components } from "../../api/schema.gen.ts";

export type JobStatus = components["schemas"]["JobStatus"];

export const JOB_STATUSES: JobStatus[] = ["queued", "leased", "succeeded", "failed", "cancelled"];

/** The kinds the contract names today. More are added over time: docs/ui.md section 2.7. */
export const JOB_KINDS = ["evaluate_run", "run_experiment_target", "credential_check"];

/** The filters of the Jobs tab, in the URL so a filtered list can be shared. */
export type JobsSearch = {
  status?: JobStatus;
  kind?: string;
  rule_id?: string;
  experiment_id?: string;
};

/** A hand-edited URL can hold anything: a number is text, and what is empty is not there. */
function text(value: unknown): string | undefined {
  if (typeof value === "number") {
    return String(value);
  }
  return typeof value === "string" && value.trim() !== "" ? value.trim() : undefined;
}

/** The router keeps a raw param the validator leaves out, so a dropped filter is set to undefined. */
export function parseJobsSearch(raw: Record<string, unknown>): JobsSearch {
  return {
    status: JOB_STATUSES.find((status) => status === raw.status),
    kind: text(raw.kind),
    rule_id: text(raw.rule_id),
    experiment_id: text(raw.experiment_id),
  };
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export const isUuid = (value: string): boolean => UUID.test(value);
