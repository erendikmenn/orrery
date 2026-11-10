import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useParams } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, useId, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { RequestLine } from "../evaluators/evaluator-form.tsx";
import { datasetOptionsKey, useDatasetOptions } from "../rules/queries.ts";
import { useRetryFocus } from "../rules/retry-focus.ts";
import { Picker } from "../rules/rule-form.tsx";
import { type Answers, answerKind, scoresFrom } from "./answers.ts";
import {
  type FeedbackConfig,
  type Queue,
  type QueueItem,
  type ReviewRound,
  type RubricItem,
  type Submission,
  itemsKey,
  queueKey,
  queuesKey,
  useFeedbackConfigs,
  useQueue,
  useReservation,
} from "./queries.ts";
import { ReviewTarget } from "./review-target.tsx";
import { TextAreaField } from "./text-area.tsx";
import { readReviewer, reviewerProblem, writeReviewer } from "./reviewer.ts";
import { clockTime } from "./view.ts";

const FROM = "/w/$workspaceId/queues/$queueId/review";

type ConfigBody = FeedbackConfig["config"];

function bounds(config: ConfigBody): string {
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

/** The text a rubric gives each answer, for whichever of its two maps it filled in. */
function Descriptions({ map }: { map: Record<string, string> | null | undefined }) {
  const entries = Object.entries(map ?? {});
  return entries.length === 0 ? null : (
    <ul className="flex flex-col text-muted">
      {entries.map(([key, text]) => (
        <li key={key} className="wrap-anywhere">
          <MonoValue>{key}</MonoValue> {text}
        </li>
      ))}
    </ul>
  );
}

function RubricAnswer({
  item,
  config,
  value,
  error,
  onChange,
}: {
  item: RubricItem;
  config: ConfigBody | undefined;
  value: string;
  error: string | null;
  onChange: (value: string) => void;
}) {
  const kind = answerKind(config);
  const required = item.is_required ?? false;
  return (
    <fieldset className="flex min-w-0 flex-col gap-1">
      <legend className="wrap-anywhere">
        <MonoValue>{item.feedback_key}</MonoValue>
        {required ? <span className="text-muted"> required</span> : null}
      </legend>
      {item.description ? <p className="text-muted wrap-anywhere">{item.description}</p> : null}
      <Descriptions map={item.value_descriptions} />
      <Descriptions map={item.score_descriptions} />
      {kind === "continuous" ? (
        <TextField
          label={`Score${bounds(config as ConfigBody)}`}
          type="number"
          name={item.feedback_key}
          step="any"
          mono
          min={config?.min ?? undefined}
          max={config?.max ?? undefined}
          value={value}
          error={error}
          onChange={(event) => onChange(event.target.value)}
        />
      ) : kind === "categorical" ? (
        <SelectField
          label="Score"
          value={value}
          error={error}
          onChange={(event) => onChange(event.target.value)}
        >
          <option value="">No answer</option>
          {(config?.categories ?? []).map((category) => (
            <option key={category.value} value={category.value}>
              {category.label ?? category.value}
            </option>
          ))}
        </SelectField>
      ) : (
        <TextAreaField
          label="Value"
          value={value}
          error={error}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
    </fieldset>
  );
}

/**
 * A submit's 404 names what went missing, and only a chosen copy destination is not the
 * item or queue under review. So the answers stay and the reviewer picks again.
 */
function isDatasetGone(error: unknown, body: Submission | undefined): boolean {
  return (
    error instanceof ApiError &&
    error.status === 404 &&
    body?.add_to_dataset === true &&
    /^dataset\b/.test(error.message)
  );
}

function ReviewForm({
  workspaceId,
  queue,
  configs,
  item,
  round,
  unreadable,
  onDone,
  onConflict,
}: {
  workspaceId: string;
  queue: Queue;
  configs: Map<string, ConfigBody>;
  item: QueueItem;
  round: ReviewRound;
  /** The target could not be read, so scoring it would be blind: it can only be skipped. */
  unreadable: boolean;
  onDone: (note: ReactNode) => void;
  onConflict: (error: unknown) => void;
}) {
  const queryClient = useQueryClient();
  const [answers, setAnswers] = useState<Answers>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const rubric = queue.rubric_items ?? [];
  const isRun = item.target_kind === "run" && Boolean(item.run_id);
  const [copy, setCopy] = useState(false);
  const [datasetId, setDatasetId] = useState(queue.default_dataset_id ?? "");
  const [datasetMissing, setDatasetMissing] = useState(false);
  const datasets = useDatasetOptions(workspaceId, isRun && copy);

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: itemsKey(workspaceId, queue.id) });
    void queryClient.invalidateQueries({ queryKey: queueKey(workspaceId, queue.id) });
    void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
  };

  const submit = useMutation({
    mutationFn: (body: Submission) =>
      inWorkspace(workspaceId).post("/annotation-queues/{queue_id}/items/{item_id}/submit", {
        path: { queue_id: queue.id, item_id: item.id },
        body,
      }),
    onSuccess: (_, body) => {
      refresh();
      onDone(body.status === "skipped" ? "Skipped." : "Saved.");
    },
    onError: (error, body) => {
      if (isDatasetGone(error, body)) {
        // What is on screen stays: only the chosen dataset is out of date.
        setDatasetId("");
        void queryClient.invalidateQueries({ queryKey: datasetOptionsKey(workspaceId) });
        return;
      }
      // Someone else changed this item, so what the queue page has cached is out of date.
      if (error instanceof ApiError && (error.status === 409 || error.status === 404)) {
        refresh();
      }
      if (error instanceof ApiError && error.status === 409) {
        onConflict(error);
      }
    },
  });

  const reviewer = round.reviewer === "" ? {} : { reviewer: round.reviewer };
  const blindNote = useId();
  const busy = submit.isPending;
  const failure =
    submit.error instanceof ApiError && submit.error.status === 409 ? null : submit.error;
  const datasetGone = isDatasetGone(failure, submit.variables);
  const gone = failure instanceof ApiError && failure.status === 404 && !datasetGone;

  const send = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy || unreadable) {
      return;
    }
    const unreadableNumbers = new Set(
      Array.from(event.currentTarget.querySelectorAll<HTMLInputElement>("input[type=number]"))
        .filter((input) => input.validity.badInput)
        .map((input) => input.name),
    );
    const result = scoresFrom(rubric, configs, answers, unreadableNumbers);
    if (!result.ok) {
      setErrors(result.errors);
      return;
    }
    setErrors({});
    if (copy && datasetId === "") {
      setDatasetMissing(true);
      return;
    }
    setDatasetMissing(false);
    submit.mutate({
      status: "completed",
      ...reviewer,
      scores: result.scores,
      add_to_dataset: copy,
      ...(copy ? { add_to_dataset_id: datasetId } : {}),
    });
  };

  const skip = () => {
    if (!busy) {
      submit.mutate({ status: "skipped", ...reviewer, scores: [], add_to_dataset: false });
    }
  };

  return (
    <form
      noValidate
      aria-label="Review"
      onSubmit={send}
      className="flex min-w-0 [flex:1_1_340px] flex-col gap-4 bg-panel p-5"
    >
      {queue.rubric_instructions ? (
        <section aria-label="Instructions" className="flex flex-col gap-1">
          <h2 className="text-label font-medium text-muted">Instructions</h2>
          <p className="wrap-anywhere whitespace-pre-wrap">{queue.rubric_instructions}</p>
        </section>
      ) : null}
      {rubric.length === 0 ? (
        <p className="text-muted">This queue has no rubric, so there is nothing to score.</p>
      ) : (
        rubric.map((rubricItem) => (
          <RubricAnswer
            key={rubricItem.feedback_key}
            item={rubricItem}
            config={configs.get(rubricItem.feedback_key)}
            value={answers[rubricItem.feedback_key] ?? ""}
            error={
              errors[rubricItem.feedback_key] ??
              fieldError(failure, `scores.${rubricItem.feedback_key}`)
            }
            onChange={(value) =>
              setAnswers((old) => ({ ...old, [rubricItem.feedback_key]: value }))
            }
          />
        ))
      )}
      {isRun ? (
        <>
          <label className="flex min-h-11 items-center gap-2 text-ink">
            <input
              type="checkbox"
              className="accent-ink"
              checked={copy}
              onChange={(event) => {
                setCopy(event.target.checked);
                if (datasetGone) {
                  submit.reset();
                }
              }}
            />
            Add this run to a dataset
          </label>
          {copy ? (
            <Picker
              label="Dataset"
              list={datasets}
              value={datasetId}
              error={
                (datasetGone
                  ? "That dataset has gone. Choose another, or untick the copy."
                  : null) ??
                fieldError(failure, "add_to_dataset_id") ??
                (datasetMissing ? "Choose a dataset." : null)
              }
              empty="This workspace has no dataset yet."
              onChange={(id) => {
                setDatasetId(id);
                if (datasetGone) {
                  submit.reset();
                }
              }}
            />
          ) : null}
        </>
      ) : null}
      {failure ? (
        <FormFailure
          error={failure}
          fields={["add_to_dataset_id", ...rubric.map((entry) => `scores.${entry.feedback_key}`)]}
        />
      ) : null}
      {unreadable ? (
        <p id={blindNote} className="text-muted">
          The target could not be read, so this item can only be skipped.
        </p>
      ) : null}
      <div className="-ml-2.5 flex flex-wrap items-center gap-2">
        {gone ? (
          <Button strong onClick={() => onDone("Moved on from an item that has gone.")}>
            Next item
          </Button>
        ) : (
          <>
            <Button
              strong={!unreadable}
              type="submit"
              aria-disabled={busy || unreadable}
              aria-describedby={unreadable ? blindNote : undefined}
            >
              {busy ? "Sending ..." : "Submit"}
            </Button>
            <Button strong={unreadable} aria-disabled={busy} onClick={skip}>
              Skip
            </Button>
          </>
        )}
      </div>
      <p className="text-muted">
        A review cannot be resubmitted. To correct one, change its feedback on the run or thread.
      </p>
    </form>
  );
}

function ConflictNote({ error }: { error: unknown }) {
  return (
    <>
      <span>
        Another reviewer holds that item, or it was already submitted. Moved to the next one.
      </span>
      <RequestLine error={error} />
    </>
  );
}

export function ReviewPage() {
  const { workspaceId, queueId } = useParams({ from: FROM });
  const queue = useQueue(workspaceId, queueId);
  const configs = useFeedbackConfigs(workspaceId);
  const [reviewer, setReviewer] = useState(readReviewer);
  const [round, setRound] = useState<ReviewRound>(() => ({
    number: 0,
    reviewer: reviewer.trim(),
  }));
  const roundNameBad = reviewerProblem(round.reviewer) !== null;
  // Not isSuccess: a failed re-read of the queue keeps its data, and the loop must go on.
  const reservation = useReservation(
    workspaceId,
    queueId,
    round,
    queue.data !== undefined && !roundNameBad,
  );
  const [note, setNote] = useState<ReactNode>(null);
  const [handled, setHandled] = useState(0);
  const backLink = useRef<HTMLAnchorElement>(null);
  const problem = reviewerProblem(reviewer);
  const configMap = useMemo(
    () => new Map(configs.data?.items.map((item) => [item.feedback_key, item.config])),
    [configs.data],
  );

  // A new round is what picks up a changed name; the control that pressed it may be gone.
  const nextRound = () => {
    setRound((old) => ({ number: old.number + 1, reviewer: reviewer.trim() }));
    backLink.current?.focus();
  };
  // The count makes each message differ: a live region only speaks when its text changes.
  const advance = (message: ReactNode) => {
    const count = handled + 1;
    setHandled(count);
    setNote(
      <>
        {message}{" "}
        <span>
          {count} {count === 1 ? "item" : "items"} this visit.
        </span>
      </>,
    );
    nextRound();
  };
  // A renewal is not tied to the item on screen: once the reservation has ended, reserving
  // again can return another item or none, and the answers typed so far go with the form.
  const renewed = (held: QueueItem, current: QueueItem | null) => {
    if (current === null) {
      setNote("Your reservation had ended, and no item is free for you now.");
      backLink.current?.focus();
    } else if (current.id !== held.id) {
      setNote(
        "Your reservation had ended, so this is a different item. What you had entered was not kept.",
      );
    } else {
      setNote(
        current.reserved_until
          ? `Reservation renewed until ${clockTime(current.reserved_until)}.`
          : "Reservation renewed.",
      );
    }
  };
  const retrying = useRetryFocus(!queue.isFetching && !configs.isFetching, () => backLink.current);

  const conflict = (error: unknown) => advance(<ConflictNote error={error} />);

  const name = queue.data?.name;
  const header = (
    <PageHeader title={name ? `Review ${name}` : "Review"}>
      <Link
        ref={backLink}
        to="/w/$workspaceId/queues/$queueId"
        params={{ workspaceId, queueId }}
        search={{}}
        className={`${STANDALONE_LINK} ml-auto`}
      >
        Back to the queue
      </Link>
    </PageHeader>
  );

  const reviewerField = (
    <div className="flex flex-wrap items-start gap-x-4 px-5 pt-3">
      <TextField
        label="Reviewer (optional)"
        autoComplete="off"
        value={reviewer}
        className="w-64 max-w-full"
        hint="Kept in this browser, and used from the next item on. Without it, the caller is recorded."
        error={problem ?? fieldError(reservation.error, "reviewer")}
        onChange={(event) => {
          setReviewer(event.target.value);
          writeReviewer(event.target.value.trim());
        }}
      />
    </div>
  );

  if (queue.data === undefined) {
    return (
      <>
        {header}
        {queue.isError ? (
          <StateView kind="error" error={queue.error} onRetry={retrying(() => queue.refetch())} />
        ) : (
          <StateView kind="loading" />
        )}
      </>
    );
  }

  return (
    <>
      {header}
      {reviewerField}
      <LiveNote className="px-5 pt-2 text-ink">{note}</LiveNote>
      <LiveNote className="pt-2">
        {queue.isError ? (
          <StaleNote error={queue.error} onRetry={retrying(() => queue.refetch())} />
        ) : null}
      </LiveNote>
      <ReservationBody
        workspaceId={workspaceId}
        queue={queue.data}
        configs={configs}
        configMap={configMap}
        reservation={reservation}
        round={round}
        onDone={advance}
        onConflict={conflict}
        onRetry={nextRound}
        onRenewed={renewed}
        onConfigsRetry={retrying(() => configs.refetch())}
        reviewerRefused={roundNameBad || fieldError(reservation.error, "reviewer") !== null}
      />
    </>
  );
}

function ReservationBody({
  workspaceId,
  queue,
  configs,
  configMap,
  reservation,
  round,
  onDone,
  onConflict,
  onRetry,
  onRenewed,
  onConfigsRetry,
  reviewerRefused,
}: {
  workspaceId: string;
  queue: Queue;
  configs: ReturnType<typeof useFeedbackConfigs>;
  configMap: Map<string, ConfigBody>;
  reservation: ReturnType<typeof useReservation>;
  round: ReviewRound;
  onDone: (note: ReactNode) => void;
  onConflict: (error: unknown) => void;
  onRetry: () => void;
  onRenewed: (held: QueueItem, current: QueueItem | null) => void;
  onConfigsRetry: () => void;
  /** The server, or this page, refused the name: fixing it is what starts the next round. */
  reviewerRefused: boolean;
}) {
  const item = reservation.data;
  const [unreadable, setUnreadable] = useState(false);
  if (item === undefined && reviewerRefused) {
    return (
      <div className="px-5 pt-2">
        <Button strong className="-ml-2.5" onClick={onRetry}>
          Find the next item
        </Button>
      </div>
    );
  }
  if (item === undefined) {
    return reservation.isError ? (
      <StateView kind="error" error={reservation.error} onRetry={onRetry} />
    ) : reservation.isPending ? (
      <StateView kind="loading" label="Finding the next item ..." />
    ) : null;
  }
  if (item === null) {
    return (
      <StateView kind="empty" title="Nothing left to review">
        <p>Every pending item has been reviewed, or another reviewer holds it.</p>
        <Link
          to="/w/$workspaceId/queues/$queueId"
          params={{ workspaceId, queueId: queue.id }}
          search={{}}
          className={STANDALONE_LINK}
        >
          Back to the queue
        </Link>
      </StateView>
    );
  }
  if (configs.isError && configs.data === undefined) {
    return <StateView kind="error" error={configs.error} onRetry={onConfigsRetry} />;
  }
  if (configs.isPending) {
    return <StateView kind="loading" label="Loading the rubric ..." />;
  }
  const renew = async () => {
    if (reservation.isFetching) {
      return;
    }
    const result = await reservation.refetch();
    if (!result.isError && result.data !== undefined) {
      onRenewed(item, result.data);
    }
  };
  return (
    <div className="flex flex-wrap gap-4 p-5">
      <div className="min-w-0 [flex:999_1_520px]">
        <p className="pb-3 text-muted">
          {item.reserved_until ? (
            <>
              Reserved until{" "}
              <time dateTime={item.reserved_until} title={item.reserved_until}>
                {clockTime(item.reserved_until)}
              </time>
            </>
          ) : (
            "Reserved"
          )}{" "}
          <Button
            className="-ml-1"
            aria-disabled={reservation.isFetching}
            onClick={() => void renew()}
          >
            {reservation.isFetching ? "Renewing ..." : "Renew"}
          </Button>
        </p>
        <LiveNote>
          {reservation.isError ? (
            <StaleNote error={reservation.error} onRetry={() => void reservation.refetch()} />
          ) : null}
        </LiveNote>
        <ReviewTarget
          key={item.id}
          workspaceId={workspaceId}
          item={item}
          onUnreadable={setUnreadable}
        />
      </div>
      <ReviewForm
        key={item.id}
        workspaceId={workspaceId}
        queue={queue}
        configs={configMap}
        item={item}
        round={round}
        unreadable={unreadable}
        onDone={onDone}
        onConflict={onConflict}
      />
    </div>
  );
}
