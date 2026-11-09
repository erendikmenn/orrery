import { type QueryKey, useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { feedbackKey, useFeedbackConfigs, useTraceFeedback } from "./use-trace.ts";
import { Refusal, Sending, useFirstFieldFocus } from "./write-state.tsx";

type Feedback = components["schemas"]["Feedback"];
type FeedbackConfig = components["schemas"]["FeedbackConfig"];
type FeedbackBody = components["schemas"]["FeedbackCreate"];
type FeedbackUpdate = components["schemas"]["FeedbackUpdate"];

type SectionProps = { workspaceId: string; traceId: string; runId: string };
/** What a new entry is about: a run, or a thread of a project. */
export type FeedbackTarget = Pick<FeedbackBody, "run_id" | "trace_id" | "project_id" | "thread_id">;

/** A version 4 UUID: crypto.randomUUID is missing on a plain-HTTP origin that is not loopback. */
function newEntryId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = ((bytes[6] as number) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] as number) & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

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

function boundsText(config: FeedbackConfig["config"] | undefined): string {
  if (config?.type !== "continuous") {
    return "";
  }
  const min = config.min ?? null;
  const max = config.max ?? null;
  if (min !== null && max !== null) {
    return ` (${min} to ${max})`;
  }
  if (min !== null) {
    return ` (at least ${min})`;
  }
  return max !== null ? ` (at most ${max})` : "";
}

function ScoreField({
  config,
  value,
  onChange,
  invalid,
  isBoolean = false,
}: {
  config: FeedbackConfig["config"] | undefined;
  value: string;
  onChange: (value: string) => void;
  invalid: boolean;
  /** A score stored as true or false, which no number field can show. */
  isBoolean?: boolean;
}) {
  if (isBoolean) {
    return (
      <Field label="Score">
        <select
          value={value}
          onChange={(event) => onChange(event.target.value)}
          aria-invalid={invalid || undefined}
          className={FIELD}
        >
          <option value="true">true</option>
          <option value="false">false</option>
          <option value="">No score</option>
        </select>
      </Field>
    );
  }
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
  return (
    <Field label={`Score${boundsText(config)}`}>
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

/** A new entry on `target`: the list it shows up in is `listKey`, a read of its scores `statsKey`. */
export function FeedbackForm({
  workspaceId,
  target,
  listKey,
  statsKey,
  configs,
  onDone,
}: {
  workspaceId: string;
  target: FeedbackTarget;
  listKey: QueryKey;
  statsKey?: QueryKey;
  configs: FeedbackConfig[];
  onDone: () => void;
}) {
  const queryClient = useQueryClient();
  const [key, setKey] = useState("");
  const [score, setScore] = useState("");
  const [comment, setComment] = useState("");
  const [blank, setBlank] = useState(false);
  // One id per entry, so a Try again cannot record it twice: the write is idempotent by id.
  const [entryId] = useState(newEntryId);
  const keysId = useId();
  const submitButton = useRef<HTMLButtonElement>(null);
  const form = useFirstFieldFocus();

  const create = useMutation({
    mutationFn: (body: FeedbackBody) => inWorkspace(workspaceId).post("/feedback", { body }),
    onSettled: () =>
      Promise.all(
        [listKey, statsKey].map((queryKey) =>
          queryKey ? queryClient.invalidateQueries({ queryKey }) : undefined,
        ),
      ),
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
      ...target,
      key: trimmed,
      source_type: "app",
      ...(score === "" ? {} : { score: Number(score) }),
      ...(comment === "" ? {} : { comment }),
    });
  };

  return (
    <form
      ref={form}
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
      {create.isError ? (
        <Refusal
          error={create.error}
          onRetry={() => {
            // Try again goes away once pressed, so the keyboard waits on the submit button.
            submitButton.current?.focus();
            send();
          }}
        />
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          ref={submitButton}
          strong
          type="submit"
          waiting={create.isPending}
          className="-ml-2.5"
        >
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
  const isBoolean = typeof entry.score === "boolean";
  const [score, setScore] = useState(initialScore);
  const [comment, setComment] = useState(entry.comment ?? "");
  const config = configs.find((item) => item.feedback_key === entry.key);
  const submitButton = useRef<HTMLButtonElement>(null);
  const form = useFirstFieldFocus();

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
      body.score = score === "" ? null : isBoolean ? score === "true" : Number(score);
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
      ref={form}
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
        isBoolean={isBoolean}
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
      {update.isError ? (
        <Refusal
          error={update.error}
          onRetry={() => {
            submitButton.current?.focus();
            send();
          }}
        />
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          ref={submitButton}
          strong
          type="submit"
          waiting={update.isPending}
          className="-ml-2.5"
        >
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

/** What an entry says: its key, score, source, time, value and comment. */
export function FeedbackFacts({ entry, readAt }: { entry: Feedback; readAt: number }) {
  const value = valueText(entry.value);
  return (
    <>
      <div className="flex flex-wrap items-baseline gap-x-3">
        <span className="font-medium wrap-anywhere">{entry.key}</span>
        <MonoValue>{scoreText(entry.score)}</MonoValue>
        <span className="text-muted">
          {entry.source_type} <TimeAgo value={entry.created_at} now={readAt} />
        </span>
      </div>
      {value ? <div className="font-mono text-label wrap-anywhere">{value}</div> : null}
      {entry.comment ? <div className="wrap-anywhere">{entry.comment}</div> : null}
    </>
  );
}

function Entry({
  workspaceId,
  traceId,
  entry,
  configs,
  readAt,
  onRemoved,
}: {
  workspaceId: string;
  traceId: string;
  entry: Feedback;
  configs: FeedbackConfig[];
  readAt: number;
  /** This entry is about to leave the page, and the keyboard's place must not go with it. */
  onRemoved: () => void;
}) {
  const queryClient = useQueryClient();
  const [mode, setMode] = useState<"view" | "edit" | "confirm">("view");
  const editButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const keepButton = useRef<HTMLButtonElement>(null);
  const consequence = useId();
  /** Which button takes the focus back once the row has returned to its resting state. */
  const handBack = useRef<"edit" | "delete" | null>(null);
  useEffect(() => {
    if (mode === "view" && handBack.current !== null) {
      (handBack.current === "edit" ? editButton : deleteButton).current?.focus();
      handBack.current = null;
    }
    // Deleting asks first: the keyboard lands on the safe answer, so a repeated Enter
    // on the first Delete cannot confirm it.
    if (mode === "confirm") {
      keepButton.current?.focus();
    }
  }, [mode]);
  const leave = (button: "edit" | "delete") => {
    handBack.current = button;
    setMode("view");
  };
  const refresh = () =>
    queryClient.invalidateQueries({ queryKey: feedbackKey(workspaceId, traceId) });
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/feedback/{feedback_id}", {
        path: { feedback_id: entry.id },
        query: {},
      }),
    onSuccess: onRemoved,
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
          onDone={() => leave("edit")}
        />
      </li>
    );
  }

  return (
    <li className="flex flex-col gap-1">
      <FeedbackFacts entry={entry} readAt={readAt} />
      {remove.isError ? <Refusal error={remove.error} onRetry={() => remove.mutate()} /> : null}
      {mode === "confirm" ? (
        <div className="flex flex-wrap items-center gap-2">
          <span id={consequence}>Delete this feedback? It cannot be undone.</span>
          <Button
            strong
            aria-describedby={consequence}
            waiting={remove.isPending}
            className="-ml-2.5"
            onClick={() => remove.mutate()}
          >
            Delete
          </Button>
          <Button
            ref={keepButton}
            aria-describedby={consequence}
            waiting={remove.isPending}
            onClick={() => leave("delete")}
          >
            Keep it
          </Button>
          <Sending pending={remove.isPending} />
        </div>
      ) : (
        <div className="-ml-2.5 flex flex-wrap items-center gap-1">
          <Button ref={editButton} onClick={() => setMode("edit")}>
            Edit
          </Button>
          <Button ref={deleteButton} onClick={() => setMode("confirm")}>
            Delete
          </Button>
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
  const addButton = useRef<HTMLButtonElement>(null);
  const focusAddAfterForm = useRef(false);
  useEffect(() => {
    if (!adding && focusAddAfterForm.current) {
      addButton.current?.focus();
      focusAddAfterForm.current = false;
    }
  }, [adding]);
  const closeForm = () => {
    focusAddAfterForm.current = true;
    setAdding(false);
  };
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
        <span className="text-muted">
          {feedback.hasNextPage
            ? "None on this step in what has been read so far."
            : "No feedback on this step."}
        </span>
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
              onRemoved={() => addButton.current?.focus()}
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
          target={{ run_id: runId, trace_id: traceId }}
          listKey={feedbackKey(workspaceId, traceId)}
          configs={configItems}
          onDone={closeForm}
        />
      ) : (
        <div>
          <Button ref={addButton} strong className="-ml-2.5" onClick={() => setAdding(true)}>
            Add feedback
          </Button>
        </div>
      )}
    </section>
  );
}
