import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { MISSING, formatDuration, formatTokens } from "../../design/format.ts";
import { StaleNote } from "../../design/state-view.tsx";
import { credentialsKey, type Credential } from "./credential-form.tsx";

type TestRequest = components["schemas"]["CredentialTest"];
type TestResult = components["schemas"]["CredentialTestResult"];
type Job = components["schemas"]["Job"];

const JOB_POLL_MS = 2000;
/** The contract's default. The dialog says it, and there is no control for another. */
const TEST_MAX_TOKENS = 16;

/** What a test came to, in the terms the dialog shows it. */
type Outcome = {
  failed: boolean;
  headline: string;
  detail?: string | null;
  facts: [label: string, value: string][];
};

const isWaiting = (job: Job) => job.status === "queued" || job.status === "leased";

function directOutcome(result: TestResult): Outcome {
  const facts: Outcome["facts"] = [
    ["Model", result.model ?? MISSING],
    ["Took", formatDuration(result.latency_ms)],
    ["Provider status", result.provider_status?.toString() ?? MISSING],
  ];
  return result.ok
    ? { failed: false, headline: "The test call worked.", facts }
    : {
        failed: true,
        headline: "The test call failed.",
        detail: result.error ?? "The provider's answer gave no reason.",
        facts,
      };
}

/** The result of a `credential_check` job, as far as it has the contract's shape. */
function checkResult(job: Job): { ok?: unknown; model?: unknown; latency_ms?: unknown } {
  const result = job.result;
  return result !== null && result !== undefined && typeof result === "object" ? result : {};
}

function jobOutcome(job: Job): Outcome {
  const attempts = `${job.charged_attempts ?? job.attempts} of ${job.max_attempts}`;
  const jobFacts: Outcome["facts"] = [
    ["Job", job.id],
    ["Status", job.status],
    ["Attempts", attempts],
  ];
  switch (job.status) {
    case "queued":
      return {
        failed: false,
        headline: "Queued. A worker must be running to take this job.",
        facts: jobFacts,
      };
    case "leased":
      return { failed: false, headline: "A worker has this job.", facts: jobFacts };
    case "failed":
      return {
        failed: true,
        headline: "The test failed.",
        detail: job.last_error ?? "The job recorded no reason.",
        facts: jobFacts,
      };
    case "cancelled":
      return { failed: false, headline: "The job was cancelled.", facts: jobFacts };
    default: {
      const result = checkResult(job);
      const facts: Outcome["facts"] = [
        ["Model", typeof result.model === "string" ? result.model : MISSING],
        ["Took", formatDuration(typeof result.latency_ms === "number" ? result.latency_ms : null)],
        ["Tokens in", formatTokens(job.usage.prompt_tokens)],
        ["Tokens out", formatTokens(job.usage.completion_tokens)],
        ["Job", job.id],
      ];
      return result.ok === false
        ? { failed: true, headline: "The test failed.", facts }
        : { failed: false, headline: "The test call worked, through a worker.", facts };
    }
  }
}

function OutcomeBody({ outcome }: { outcome: Outcome }) {
  return (
    <div className="flex flex-col gap-2">
      <p className={outcome.failed ? "font-medium text-accent" : "font-medium"}>
        {outcome.headline}
      </p>
      {outcome.detail ? (
        <p className={outcome.failed ? "font-mono text-label text-accent" : ""}>{outcome.detail}</p>
      ) : null}
      <dl className="flex flex-wrap gap-x-5 gap-y-2">
        {outcome.facts.map(([label, value]) => (
          <div key={label} className="min-w-0">
            <dt className="text-label text-muted">{label}</dt>
            <dd className="font-mono text-label">{value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** What the page has learned about the test, read out as it changes. */
function OutcomeView({ outcome, sending }: { outcome: Outcome | null; sending: boolean }) {
  const failed = outcome?.failed === true;
  return (
    <>
      <output className="block">
        {sending ? <p>Sending the test call ...</p> : null}
        {outcome !== null && !failed ? <OutcomeBody outcome={outcome} /> : null}
      </output>
      {failed ? (
        <div role="alert">
          <OutcomeBody outcome={outcome} />
        </div>
      ) : null}
    </>
  );
}

function useTestJob(workspaceId: string, started: Job | null) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "jobs", started?.id),
    queryFn: () =>
      inWorkspace(workspaceId).get("/jobs/{job_id}", {
        path: { job_id: started?.id as string },
      }),
    enabled: started !== null,
    initialData: started ?? undefined,
    // Hidden tabs do not poll, and a read that gave up stops until Try again: section 4.6.
    refetchInterval: (query) =>
      query.state.data && isWaiting(query.state.data) && query.state.status !== "error"
        ? JOB_POLL_MS
        : false,
  });
}

type TestDialogProps = {
  workspaceId: string;
  credential: Credential;
  onClose: () => void;
};

/** One real provider call, or a job that makes it. docs/ui.md section 7.8. */
export function TestCredentialDialog({ workspaceId, credential, onClose }: TestDialogProps) {
  const queryClient = useQueryClient();
  const [model, setModel] = useState(credential.default_model ?? "");
  const [throughWorker, setThroughWorker] = useState(false);
  const [direct, setDirect] = useState<TestResult | null>(null);
  const [started, setStarted] = useState<Job | null>(null);
  const sendButton = useRef<HTMLButtonElement>(null);

  const send = useMutation({
    mutationFn: (request: TestRequest) =>
      inWorkspace(workspaceId).post("/provider-credentials/{credential_id}/test", {
        path: { credential_id: credential.id },
        body: request,
      }),
    onMutate: () => {
      setDirect(null);
      setStarted(null);
    },
    onSuccess: (result) => {
      if ("ok" in result) {
        setDirect(result);
      } else {
        setStarted(result);
      }
    },
  });

  const job = useTestJob(workspaceId, started);
  const polled = job.data;
  const waiting = polled !== undefined && started !== null && isWaiting(polled);
  const finished = polled !== undefined && started !== null && !isWaiting(polled);

  // Only the LLM proxy records a credential's last use, so only a job's test can change it.
  useEffect(() => {
    if (finished) {
      void queryClient.invalidateQueries({ queryKey: credentialsKey(workspaceId) });
    }
  }, [finished, queryClient, workspaceId]);

  const running = send.isPending || waiting;

  const request = () => {
    if (!running) {
      send.mutate({
        model: model.trim() === "" ? undefined : model.trim(),
        through_worker: throughWorker,
        max_tokens: TEST_MAX_TOKENS,
      });
    }
  };

  const handle = (event: FormEvent) => {
    event.preventDefault();
    request();
  };

  let outcome: Outcome | null = null;
  if (direct !== null) {
    outcome = directOutcome(direct);
  } else if (polled !== undefined && started !== null) {
    outcome = jobOutcome(polled);
  }

  return (
    <Dialog title={`Test ${credential.name}`} onClose={onClose} busy={send.isPending}>
      <form onSubmit={handle} className="flex flex-col gap-3">
        <p>
          This sends one real chat completion to the provider with the stored key, with a limit of{" "}
          {TEST_MAX_TOKENS} output tokens. The provider charges for it.
        </p>
        <TextField
          label="Model"
          required={credential.default_model === null || credential.default_model === undefined}
          mono
          autoComplete="off"
          spellCheck={false}
          value={model}
          onChange={(event) => setModel(event.target.value)}
          // Only the button that says it spends money sends: an Enter held on a row's Test
          // button repeats into this field, which would otherwise submit the form.
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.preventDefault();
            }
          }}
          error={fieldError(send.error, "model")}
        />
        <div className="flex flex-col gap-1">
          <div>
            <button
              type="button"
              aria-pressed={throughWorker}
              onClick={() => setThroughWorker((current) => !current)}
              className="min-h-11 rounded-md px-2.5 font-medium text-muted hover:bg-hover aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
            >
              Through worker
            </button>
          </div>
          <p className="text-muted">
            Runs the call as a job, through the queue, a worker and the proxy, instead of from
            orrery itself. A worker must be running.
          </p>
        </div>
        <OutcomeView outcome={outcome} sending={send.isPending} />
        {job.isError && polled !== undefined ? (
          <div className="-mx-5">
            <StaleNote
              error={job.error}
              onRetry={() => {
                sendButton.current?.focus();
                void job.refetch();
              }}
            />
          </div>
        ) : null}
        <FormFailure
          error={send.error}
          fields={["model"]}
          onRetry={request}
          focusOnRetry={sendButton}
        />
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={send.isPending} onClick={() => !send.isPending && onClose()}>
            Close
          </Button>
          <Button ref={sendButton} type="submit" strong aria-disabled={running}>
            {running ? "Testing ..." : "Send test call (spends money)"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
