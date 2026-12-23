import { type QueryKey, useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useId, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import type { JsonLine } from "../../api/json-lossless.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { JsonView } from "../../design/json-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { useFeedbackConfigs } from "../trace/use-trace.ts";
import {
  Refusal,
  Sending,
  useFirstFieldFocus,
  useSubmitStaysInView,
} from "../trace/write-state.tsx";

export type Feedback = components["schemas"]["Feedback"];
type FeedbackConfig = components["schemas"]["FeedbackConfig"];
type FeedbackBody = components["schemas"]["FeedbackCreate"];
type FeedbackUpdate = components["schemas"]["FeedbackUpdate"];
type ConfigBody = FeedbackConfig["config"];

/** What a new entry is about: a run, a thread of a project, or the project. */
export type FeedbackTarget = Pick<FeedbackBody, "run_id" | "trace_id" | "project_id" | "thread_id">;

/** A version 4 UUID: crypto.randomUUID is missing on a plain-HTTP origin that is not loopback. */
export function newEntryId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = ((bytes[6] as number) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] as number) & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function scoreText(score: Feedback["score"]): string {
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

/** The longest value shown as it is. A longer one, or any JSON, stays collapsed. */
const SHORT_VALUE = 80;

const isShort = (value: unknown, text: string) =>
  typeof value !== "object" && text.length <= SHORT_VALUE;

function boundsText(config: ConfigBody | undefined): string {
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

/** What a key's config asks for. A key without a config is free text: docs/ui.md section 7.7. */
function fieldKind(config: ConfigBody | undefined): "score" | "text" {
  return config?.type === "continuous" || config?.type === "categorical" ? "score" : "text";
}

/** Names a field the server refused, and ties it to the message saying why. */
type FieldMark = { "aria-invalid": true; "aria-describedby": string };

const markOf = (refused: boolean, messageId: string): FieldMark | undefined =>
  refused ? { "aria-invalid": true, "aria-describedby": messageId } : undefined;

/**
 * Stands in for the fields a key's config decides while the configs are unread. Guessing
 * would offer free text on a key whose config asks for a score, and the server would store it.
 */
function ConfigsUnread({
  configs,
  focusAfter,
}: {
  configs: ReturnType<typeof useFeedbackConfigs>;
  focusAfter: () => HTMLElement | null;
}) {
  if (!configs.isError) {
    return <span className="text-muted">Loading ...</span>;
  }
  return (
    <Refusal
      error={configs.error}
      lead="The score and value fields depend on this key's config, which could not be read."
      onRetry={() => {
        // Try again goes away once its read works, so the keyboard waits on the submit button.
        focusAfter()?.focus();
        void configs.refetch();
      }}
    />
  );
}

function ScoreField({
  config,
  value,
  onChange,
  mark,
  isBoolean = false,
  bounded = true,
}: {
  config: ConfigBody | undefined;
  value: string;
  onChange: (value: string) => void;
  mark: FieldMark | undefined;
  /** A score stored as true or false, which no number field can show. */
  isBoolean?: boolean;
  /** Off for a stored score left alone: an edit of the comment does not check it. */
  bounded?: boolean;
}) {
  if (isBoolean) {
    return (
      <Field label="Score">
        <select
          value={value}
          onChange={(event) => onChange(event.target.value)}
          {...mark}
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
    const categories = config.categories ?? [];
    // A score stored before the config changed is still shown as what it is.
    const known = value === "" || categories.some((category) => String(category.value) === value);
    return (
      <Field label="Score">
        <select
          value={value}
          onChange={(event) => onChange(event.target.value)}
          {...mark}
          className={FIELD}
        >
          <option value="">No score</option>
          {known ? null : <option value={value}>{value}</option>}
          {categories.map((category) => (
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
        min={bounded ? (config?.min ?? undefined) : undefined}
        max={bounded ? (config?.max ?? undefined) : undefined}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        {...mark}
        className={FIELD}
      />
    </Field>
  );
}

function ValueField({
  value,
  onChange,
  mark,
}: {
  value: string;
  onChange: (value: string) => void;
  mark: FieldMark | undefined;
}) {
  return (
    <Field label="Value">
      <input
        value={value}
        onChange={(event) => onChange(event.target.value)}
        {...mark}
        autoComplete="off"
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
  suggestions = [],
  onDone,
}: {
  workspaceId: string;
  target: FeedbackTarget;
  listKey: QueryKey;
  statsKey?: QueryKey;
  /** Keys in use beyond those with a config. */
  suggestions?: string[];
  onDone: () => void;
}) {
  const queryClient = useQueryClient();
  const [key, setKey] = useState("");
  const [score, setScore] = useState("");
  const [text, setText] = useState("");
  const [comment, setComment] = useState("");
  const [blank, setBlank] = useState(false);
  // One id per entry, so a Try again cannot record it twice: the write is idempotent by id.
  const [entryId] = useState(newEntryId);
  const keysId = useId();
  const blankId = useId();
  const refusalId = useId();
  const submitButton = useRef<HTMLButtonElement>(null);
  const form = useFirstFieldFocus();
  const configs = useFeedbackConfigs(workspaceId);
  const configItems = configs.data?.items;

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

  const configFor = (name: string) =>
    configItems?.find((item) => item.feedback_key === name.trim());
  const config = configFor(key)?.config;
  // Until the configs are read, neither field is offered and neither is sent.
  const kind = configItems === undefined ? "unread" : fieldKind(config);
  const refusedField =
    create.error instanceof ApiError && create.error.status === 400 ? create.error.field : null;
  const keys = [
    ...new Set([...(configItems ?? []).map((item) => item.feedback_key), ...suggestions]),
  ].sort();
  useSubmitStaysInView(submitButton, create.error);

  const changeKey = (next: string) => {
    // A score picked for one key means nothing on another key's scale.
    if (configFor(next) !== configFor(key)) {
      setScore("");
      setText("");
    }
    setKey(next);
  };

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
      ...(kind === "score" && score !== "" ? { score: Number(score) } : {}),
      ...(kind === "text" && text !== "" ? { value: text } : {}),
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
          onChange={(event) => changeKey(event.target.value)}
          list={keysId}
          aria-required="true"
          {...(blank ? markOf(true, blankId) : markOf(refusedField === "key", refusalId))}
          autoComplete="off"
          className={FIELD}
        />
        <datalist id={keysId}>
          {keys.map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
        </datalist>
      </Field>
      {blank ? (
        <p id={blankId} role="alert" className="font-medium text-accent">
          Feedback needs a key.
        </p>
      ) : null}
      {kind === "unread" ? (
        <ConfigsUnread configs={configs} focusAfter={() => submitButton.current} />
      ) : kind === "score" ? (
        <ScoreField
          config={config}
          value={score}
          onChange={setScore}
          mark={markOf(refusedField === "score", refusalId)}
        />
      ) : (
        <ValueField
          value={text}
          onChange={setText}
          mark={markOf(refusedField === "value", refusalId)}
        />
      )}
      <Field label="Comment">
        <input
          value={comment}
          onChange={(event) => setComment(event.target.value)}
          {...markOf(refusedField === "comment", refusalId)}
          className={FIELD}
        />
      </Field>
      {create.isError ? (
        <Refusal
          id={refusalId}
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

/**
 * What an entry's value becomes when its score moves to another category. Undefined leaves
 * the value alone: only a value naming the old category, by label or by number, moves.
 */
function movedValue(
  config: ConfigBody | undefined,
  value: unknown,
  from: string,
  to: string,
): string | number | null | undefined {
  const categoryOf = (score: string) =>
    config?.categories?.find((category) => String(category.value) === score);
  const old = categoryOf(from);
  if (config?.type !== "categorical" || !old || value === undefined || value === null) {
    return undefined;
  }
  const byNumber = value === old.value;
  if (!byNumber && value !== (old.label ?? old.value)) {
    return undefined;
  }
  if (to === "") {
    return null;
  }
  const next = categoryOf(to);
  return next && (byNumber ? next.value : (next.label ?? next.value));
}

/** Corrects an entry: the fields of its key's config, and any score it already holds. */
export function FeedbackEditForm({
  workspaceId,
  entry,
  listKey,
  onDone,
}: {
  workspaceId: string;
  entry: Feedback;
  listKey: QueryKey;
  onDone: () => void;
}) {
  const queryClient = useQueryClient();
  const initialScore = entry.score === null || entry.score === undefined ? "" : String(entry.score);
  const isBoolean = typeof entry.score === "boolean";
  const configs = useFeedbackConfigs(workspaceId);
  const configItems = configs.data?.items;
  const config = configItems?.find((item) => item.feedback_key === entry.key)?.config;
  // Unread configs leave only the comment: a score cannot be checked, nor a value moved.
  const kind = configItems === undefined ? "unread" : fieldKind(config);
  // An entry that already has a score keeps its score field, or it could not be corrected.
  const showScore =
    kind !== "unread" && (kind === "score" || isBoolean || typeof entry.score === "number");
  // JSON that is not text is read in full and is not edited here.
  const textValue = entry.value === undefined || entry.value === null ? "" : entry.value;
  const canEditText = kind === "text" && typeof textValue === "string";
  const [score, setScore] = useState(initialScore);
  const [text, setText] = useState(typeof textValue === "string" ? textValue : "");
  const [comment, setComment] = useState(entry.comment ?? "");
  const refusalId = useId();
  const submitButton = useRef<HTMLButtonElement>(null);
  const form = useFirstFieldFocus();

  const update = useMutation({
    mutationFn: (body: FeedbackUpdate) =>
      inWorkspace(workspaceId).patch("/feedback/{feedback_id}", {
        path: { feedback_id: entry.id },
        body,
        contentType: "application/merge-patch+json",
      }),
    onSettled: () => queryClient.invalidateQueries({ queryKey: listKey }),
    onSuccess: onDone,
  });

  const refusedField =
    update.error instanceof ApiError && update.error.status === 400 ? update.error.field : null;
  useSubmitStaysInView(submitButton, update.error);

  const send = () => {
    const body: FeedbackUpdate = {};
    if (score !== initialScore) {
      body.score = score === "" ? null : isBoolean ? score === "true" : Number(score);
      // A value naming the old category would otherwise contradict the new score.
      const moved = movedValue(config, entry.value, initialScore, score);
      if (moved !== undefined) {
        body.value = moved;
      }
    }
    if (canEditText && text !== textValue) {
      body.value = text === "" ? null : text;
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
      {showScore ? (
        <ScoreField
          config={config}
          value={score}
          onChange={setScore}
          isBoolean={isBoolean}
          bounded={score !== initialScore}
          mark={markOf(refusedField === "score", refusalId)}
        />
      ) : null}
      {kind === "unread" ? (
        <ConfigsUnread configs={configs} focusAfter={() => submitButton.current} />
      ) : null}
      {canEditText ? (
        <ValueField
          value={text}
          onChange={setText}
          mark={markOf(refusedField === "value", refusalId)}
        />
      ) : null}
      <Field label="Comment">
        <input
          value={comment}
          onChange={(event) => setComment(event.target.value)}
          {...markOf(refusedField === "comment", refusalId)}
          className={FIELD}
        />
      </Field>
      {update.isError ? (
        <Refusal
          id={refusalId}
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

/** Any JSON, collapsed until asked for. A short scalar has nothing to collapse. */
function CollapsedValue({
  label,
  value,
  lines,
}: {
  label: string;
  value: unknown;
  /** The value as read with its numbers exact, where a screen has read it so. */
  lines?: JsonLine[];
}) {
  // A bare number read exactly: valueText would print `value`, which JSON.parse has rounded.
  const exact = typeof value === "number" && lines?.length === 1 ? lines[0]?.text : undefined;
  const text = exact ?? valueText(value);
  if (text === null) {
    return null;
  }
  if (isShort(value, text)) {
    return (
      <div className="font-mono text-label wrap-anywhere">
        {label === "Value" ? null : <span className="font-sans text-muted">{label} </span>}
        {text}
      </div>
    );
  }
  return (
    <details className="group">
      {/* `flex` removes the native marker, so the mark of a fold line stands in for it. */}
      <summary className="flex min-h-11 cursor-pointer items-center font-medium text-muted before:mr-1 before:content-['▸'] group-open:before:content-['▾'] hover:text-ink">
        {label}
      </summary>
      {lines ? (
        <JsonView lines={lines} label={label} />
      ) : (
        <div className="font-mono text-label wrap-anywhere">{text}</div>
      )}
    </details>
  );
}

/** What an entry says: its key, score, source, time, value, correction and comment. */
export function FeedbackFacts({
  entry,
  readAt,
  workspaceId,
  valueLines,
  correctionLines,
}: {
  entry: Feedback;
  readAt: number;
  /** Given, a `model` entry links to the evaluator's run. */
  workspaceId?: string;
  valueLines?: JsonLine[];
  correctionLines?: JsonLine[];
}) {
  const evaluatorRun =
    workspaceId !== undefined && entry.source_type === "model" ? entry.source_run_id : null;
  return (
    <>
      <div className="flex flex-wrap items-baseline gap-x-3">
        <span
          className={`font-medium wrap-anywhere ${entry.is_error === true ? "text-accent" : ""}`}
        >
          {entry.key}
        </span>
        <MonoValue>{scoreText(entry.score)}</MonoValue>
        <span className="text-muted">
          {entry.source_type} <TimeAgo value={entry.created_at} now={readAt} />
        </span>
        {entry.is_error === true ? <span className="font-medium text-accent">error</span> : null}
      </div>
      <CollapsedValue label="Value" value={entry.value} lines={valueLines} />
      <CollapsedValue label="Correction" value={entry.correction} lines={correctionLines} />
      {entry.comment ? <div className="wrap-anywhere">{entry.comment}</div> : null}
      {evaluatorRun && workspaceId !== undefined ? (
        <div>
          {/* An evaluator's run is the root of its own trace, so its id is the trace's. */}
          <Link
            to="/w/$workspaceId/traces/$traceId"
            params={{ workspaceId, traceId: evaluatorRun }}
            search={{ step: evaluatorRun }}
            className="inline-flex min-h-11 items-center text-ink underline"
          >
            Open the evaluator&apos;s run
          </Link>
        </div>
      ) : null}
    </>
  );
}

/** One entry with its Edit and Delete, shared by the step panel and the Feedback page. */
export function FeedbackEntry({
  workspaceId,
  entry,
  listKey,
  readAt,
  valueLines,
  correctionLines,
  onRemoved,
}: {
  workspaceId: string;
  entry: Feedback;
  /** What a write of this entry invalidates. */
  listKey: QueryKey;
  readAt: number;
  valueLines?: JsonLine[];
  correctionLines?: JsonLine[];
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
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/feedback/{feedback_id}", {
        path: { feedback_id: entry.id },
        query: {},
      }),
    onSuccess: onRemoved,
    onSettled: () => queryClient.invalidateQueries({ queryKey: listKey }),
  });

  if (mode === "edit") {
    return (
      <FeedbackEditForm
        workspaceId={workspaceId}
        entry={entry}
        listKey={listKey}
        onDone={() => leave("edit")}
      />
    );
  }

  return (
    <div className="flex flex-col gap-1">
      <FeedbackFacts
        entry={entry}
        readAt={readAt}
        workspaceId={workspaceId}
        valueLines={valueLines}
        correctionLines={correctionLines}
      />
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
    </div>
  );
}
