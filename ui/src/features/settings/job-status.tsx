/** A job's status as the API words it. Only `failed` needs a look, and it says so in the word. */
export function JobStatusText({ status }: { status: string }) {
  return (
    <span className={status === "failed" ? "font-medium text-accent" : "text-muted"}>{status}</span>
  );
}

/** Whether a worker can still change this job, so it is worth reading again. */
export const isLive = (status: string): boolean => status === "queued" || status === "leased";

export const JOB_POLL_MS = 2000;
