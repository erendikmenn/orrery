import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { feedbackKey, useFeedbackConfigs, useTraceFeedback } from "./use-trace.ts";

type Feedback = components["schemas"]["Feedback"];
type FeedbackConfig = components["schemas"]["FeedbackConfig"];
type FeedbackBody = components["schemas"]["FeedbackCreate"];
type FeedbackUpdate = components["schemas"]["FeedbackUpdate"];

type SectionProps = { workspaceId: string; traceId: string; runId: string };

function scoreText(score: Feedback["score"]): string {
  if (score === null || score === undefined) {
    return MISSING;
  }
  return String(score);
}

function valueText(value: unknown): string | null {
  if (value === undefined || value === null) {
    return null;
  }
  return typeof value === "string" ? value : JSON.stringify(value);
}

/** Says a write is on its way. Always there: a live region only speaks when its text changes. */
function Sending({ pending }: { pending: boolean }) {
  return <output className="self-center text-muted">{pending ? "Sending ..." : null}</output>;
}

function Refusal({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  const { title, message, requestId, canRetry } = describeError(error);
  return (
    <div role="alert" className="flex flex-col gap-1 wrap-anywhere">
      <p className="font-medium text-accent">{title}</p>
      <p>{message}</p>
      {requestId ? (
        <p className="text-muted">
          Request id <MonoValue>{requestId}</MonoValue>
        </p>
      ) : null}
      {canRetry && onRetry ? (
        <div>
          <Button className="-ml-2.5" onClick={onRetry}>
            Try again
          </Button>
        </div>
      ) : null}
    </div>
  );
}

function ScoreField({
  config,
  value,
  onChange,
  invalid,
}: {
  config: FeedbackConfig["config"] | undefined;
  value: string;
  onChange: (value: string) => void;
  invalid: boolean;
}) {
  if (config?.type === "categorical") {
    return (
      <Field label="Score">
        <select
          value={value}
          onChange={(event) => onChange(event.target.value)}
          aria-invalid={invalid || undefined}
          className={FIELD}
        >
          <option value="">No score</option>
          {(config.categories ?? []).map((category) => (
            <option key={category.value} value={category.value}>
              {category.label ?? category.value}
            </option>
          ))}
        </select>
      </Field>
    );
  }
  const bounds =
    config?.type === "continuous" && config.min !== null && config.min !== undefined
      ? ` (${config.min} to ${config.max})`
      : "";
  return (
    <Field label={`Score${bounds}`}>
      <input
        type="number"
        step="any"
        min={config?.min ?? undefined}
        max={config?.max ?? undefined}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        aria-invalid={invalid || undefined}
        className={FIELD}
      />
    </Field>
  );
}

function FeedbackForm({
  workspaceId,
  traceId,
  runId,
  configs,
  onDone,
}: SectionProps & { configs: FeedbackConfig[]; onDone: () => void }) {
  const queryClient = useQueryClient();
  const [key, setKey] = useState("");
  const [score, setScore] = useState("");
  const [comment, setComment] = useState("");
  const [blank, setBlank] = useState(false);
  // One id per entry, so a Try again cannot record it twice: the write is idempotent by id.
  const [entryId] = useState(() => crypto.randomUUID());
  const keysId = useId();

  const create = useMutation({
    mutationFn: (body: FeedbackBody) => inWorkspace(workspaceId).post("/feedback", { body }),
    onSettled: () => queryClient.invalidateQueries({ queryKey: feedbackKey(workspaceId, traceId) }),
    onSuccess: onDone,
  });

  const config = configs.find((item) => item.feedback_key === key.trim());
  const refusedField =
    create.error instanceof ApiError && create.error.status === 400 ? create.error.field : null;

  const send = () => {
    const trimmed = key.trim();
    if (trimmed === "") {
      setBlank(true);
      return;
    }
    setBlank(false);
    create.mutate({
      id: entryId,
      run_id: runId,
      trace_id: traceId,
      key: trimmed,
      source_type: "app",
      ...(score === "" ? {} : { score: Number(score) }),
      ...(comment === "" ? {} : { comment }),
    });
  };

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!create.isPending) {
          send();
        }
      }}
      className="flex flex-col gap-3 rounded-md bg-bg p-3"
    >
      <Field label="Key" required>
        <input
          value={key}
          onChange={(event) => setKey(event.target.value)}
          list={keysId}
          aria-required="true"
          aria-invalid={blank || refusedField === "key" || undefined}
          autoComplete="off"
          className={FIELD}
        />
        <datalist id={keysId}>
          {configs.map((item) => (
            <option key={item.feedback_key} value={item.feedback_key}>
              {item.feedback_key}
            </option>
          ))}
        </datalist>
      </Field>
      {blank ? (
        <p role="alert" className="font-medium text-accent">
          Feedback needs a key.
        </p>
      ) : null}
      <ScoreField
        config={config?.config}
        value={score}
        onChange={setScore}
        invalid={refusedField === "score"}
      />
      <Field label="Comment">
        <input
          value={comment}
          onChange={(event) => setComment(event.target.value)}
          aria-invalid={refusedField === "comment" || undefined}
          className={FIELD}
        />
      </Field>
      {create.isError ? <Refusal error={create.error} onRetry={send} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button strong type="submit" waiting={create.isPending} className="-ml-2.5">
          Add feedback
        </Button>
        <Button waiting={create.isPending} onClick={onDone}>
          Cancel
        </Button>
        <Sending pending={create.isPending} />
      </div>
    </form>
  );
}

function EditForm({
  workspaceId,
  traceId,
  entry,
  configs,
  onDone,
}: {
  workspaceId: string;
  traceId: string;
  entry: Feedback;
  configs: FeedbackConfig[];
  onDone: () => void;
}) {
  const queryClient = useQueryClient();
  const initialScore = entry.score === null || entry.score === undefined ? "" : String(entry.score);
  const [score, setScore] = useState(initialScore);
  const [comment, setComment] = useState(entry.comment ?? "");
  const config = configs.find((item) => item.feedback_key === entry.key);

  const update = useMutation({
    mutationFn: (body: FeedbackUpdate) =>
      inWorkspace(workspaceId).patch("/feedback/{feedback_id}", {
        path: { feedback_id: entry.id },
        body,
        contentType: "application/merge-patch+json",
      }),
    onSettled: () => queryClient.invalidateQueries({ queryKey: feedbackKey(workspaceId, traceId) }),
    onSuccess: onDone,
  });

  const send = () => {
    const body: FeedbackUpdate = {};
    if (score !== initialScore) {
      body.score = score === "" ? null : Number(score);
    }
    if (comment !== (entry.comment ?? "")) {
      body.comment = comment === "" ? null : comment;
    }
    if (Object.keys(body).length === 0) {
      onDone();
      return;
    }
    update.mutate(body);
  };

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!update.isPending) {
          send();
        }
      }}
      className="flex flex-col gap-3 rounded-md bg-bg p-3"
    >
      <ScoreField
        config={config?.config}
        value={score}
        onChange={setScore}
        invalid={
          update.error instanceof ApiError &&
          update.error.status === 400 &&
          update.error.field === "score"
        }
      />
      <Field label="Comment">
        <input
          value={comment}
          onChange={(event) => setComment(event.target.value)}
          className={FIELD}
        />
      </Field>
      {update.isError ? <Refusal error={update.error} onRetry={send} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button strong type="submit" waiting={update.isPending} className="-ml-2.5">
          Save
        </Button>
        <Button waiting={update.isPending} onClick={onDone}>
          Cancel
        </Button>
        <Sending pending={update.isPending} />
      </div>
    </form>
  );
}

function Entry({
  workspaceId,
  traceId,
  entry,
  configs,
  readAt,
}: {
  workspaceId: string;
  traceId: string;
  entry: Feedback;
  configs: FeedbackConfig[];
  readAt: number;
}) {
  const queryClient = useQueryClient();
  const [mode, setMode] = useState<"view" | "edit" | "confirm">("view");
  const refresh = () =>
    queryClient.invalidateQueries({ queryKey: feedbackKey(workspaceId, traceId) });
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/feedback/{feedback_id}", {
        path: { feedback_id: entry.id },
        query: {},
      }),
    onSettled: refresh,
  });

  if (mode === "edit") {
    return (
      <li>
        <EditForm
          workspaceId={workspaceId}
          traceId={traceId}
          entry={entry}
          configs={configs}
          onDone={() => setMode("view")}
        />
      </li>
    );
  }

  const value = valueText(entry.value);
  return (
    <li className="flex flex-col gap-1">
      <div className="flex flex-wrap items-baseline gap-x-3">
        <span className="font-medium wrap-anywhere">{entry.key}</span>
        <MonoValue>{scoreText(entry.score)}</MonoValue>
        <span className="text-muted">
          {entry.source_type} <TimeAgo value={entry.created_at} now={readAt} />
        </span>
      </div>
      {value ? <div className="font-mono text-label wrap-anywhere">{value}</div> : null}
      {entry.comment ? <div className="wrap-anywhere">{entry.comment}</div> : null}
      {remove.isError ? <Refusal error={remove.error} onRetry={() => remove.mutate()} /> : null}
      {mode === "confirm" ? (
        <div className="flex flex-wrap items-center gap-2">
          <span>Delete this feedback? It cannot be undone.</span>
          <Button
            strong
            waiting={remove.isPending}
            className="-ml-2.5"
            onClick={() => remove.mutate()}
          >
            Delete
          </Button>
          <Button waiting={remove.isPending} onClick={() => setMode("view")}>
            Keep it
          </Button>
          <Sending pending={remove.isPending} />
        </div>
      ) : (
        <div className="-ml-2.5 flex flex-wrap items-center gap-1">
          <Button onClick={() => setMode("edit")}>Edit</Button>
          <Button onClick={() => setMode("confirm")}>Delete</Button>
        </div>
      )}
    </li>
  );
}

/** The feedback on one step, with its add form. docs/ui.md section 7.4. */
export function FeedbackSection({ workspaceId, traceId, runId }: SectionProps) {
  const feedback = useTraceFeedback(workspaceId, traceId);
  const configs = useFeedbackConfigs(workspaceId);
  const [adding, setAdding] = useState(false);
  const entries = (feedback.data?.pages.flatMap((page) => page.items) ?? []).filter(
    (entry) => entry.run_id === runId,
  );
  const configItems = configs.data?.items ?? [];

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-label font-medium text-muted">Feedback</h3>
      {feedback.isPending ? <span className="text-muted">Loading ...</span> : null}
      {feedback.isError ? (
        <StateView kind="error" error={feedback.error} onRetry={() => void feedback.refetch()} />
      ) : null}
      {feedback.isSuccess && entries.length === 0 ? (
        <span className="text-muted">No feedback on this step.</span>
      ) : null}
      {entries.length > 0 ? (
        <ul className="flex flex-col gap-3">
          {entries.map((entry) => (
            <Entry
              key={entry.id}
              workspaceId={workspaceId}
              traceId={traceId}
              entry={entry}
              configs={configItems}
              readAt={feedback.dataUpdatedAt}
            />
          ))}
        </ul>
      ) : null}
      {feedback.hasNextPage ? (
        <div>
          <Button
            className="-ml-2.5"
            waiting={feedback.isFetchingNextPage}
            onClick={() => void feedback.fetchNextPage()}
          >
            {feedback.isFetchingNextPage ? "Loading ..." : "Load more feedback"}
          </Button>
        </div>
      ) : null}
      {adding ? (
        <FeedbackForm
          workspaceId={workspaceId}
          traceId={traceId}
          runId={runId}
          configs={configItems}
          onDone={() => setAdding(false)}
        />
      ) : (
        <div>
          <Button strong className="-ml-2.5" onClick={() => setAdding(true)}>
            Add feedback
          </Button>
        </div>
      )}
    </section>
  );
}
