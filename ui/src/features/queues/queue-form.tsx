import type { UseMutationResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, type Ref, useEffect, useRef, useState } from "react";

import { Button } from "../../design/button.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { useDatasetOptions } from "../rules/queries.ts";
import { Picker } from "../rules/rule-form.tsx";
import {
  type QueueDraft,
  type QueueDraftErrors,
  type RubricRow,
  newRubricRow,
  writeFromDraft,
} from "./draft.ts";
import { type Queue, type QueueWrite, useFeedbackConfigs } from "./queries.ts";
import { TextAreaField } from "./text-area.tsx";

/** The fields this form has a control for, so a refusal shows beside it. */
const MARKED = [
  "name",
  "reservation_seconds",
  "default_dataset_id",
  "rubric_items",
  "feedback_key",
];

function RubricEditor({
  workspaceId,
  rows,
  errors,
  serverError,
  onChange,
}: {
  workspaceId: string;
  rows: RubricRow[];
  errors: Record<string, string>;
  serverError: string | null;
  onChange: (rows: RubricRow[]) => void;
}) {
  const configs = useFeedbackConfigs(workspaceId);
  const addButton = useRef<HTMLButtonElement>(null);
  const rubricSection = useRef<HTMLElement>(null);
  const focusRow = useRef<string | null>(null);
  const firstOfRow = useRef<HTMLSelectElement>(null);

  useEffect(() => {
    if (focusRow.current !== null) {
      focusRow.current = null;
      firstOfRow.current?.focus();
    }
  });

  const keys = configs.data?.items.map((config) => config.feedback_key) ?? [];
  const update = (row: string, change: Partial<RubricRow>) =>
    onChange(rows.map((item) => (item.row === row ? { ...item, ...change } : item)));

  return (
    <section ref={rubricSection} aria-label="Rubric" tabIndex={-1} className="flex flex-col gap-3">
      <h2 className="text-label font-medium text-muted">Rubric</h2>
      <p className="text-muted">
        Each item is scored by the feedback key it names, in the way that key is configured.
      </p>
      {configs.isPending ? <StateView kind="loading" label="Loading feedback keys ..." /> : null}
      {configs.isError ? (
        <div className="-mx-5">
          <StateView kind="error" error={configs.error} onRetry={() => void configs.refetch()} />
        </div>
      ) : null}
      {configs.isSuccess && keys.length === 0 ? (
        <p className="text-muted">
          This workspace has no feedback key yet.{" "}
          <Link
            to="/w/$workspaceId/settings/feedback-keys"
            params={{ workspaceId }}
            className="text-ink underline"
          >
            Feedback keys
          </Link>
          .
        </p>
      ) : null}
      {rows.map((row, index) => (
        <div key={row.row} className="flex flex-wrap items-start gap-2 rounded-md bg-panel p-3">
          <SelectField
            ref={rows.length - 1 === index ? firstOfRow : undefined}
            label={`Feedback key ${index + 1}`}
            value={row.feedback_key}
            error={errors[row.row] ?? null}
            className="min-w-44 flex-1"
            onChange={(event) => update(row.row, { feedback_key: event.target.value })}
          >
            {row.feedback_key === "" ? (
              <option value="" disabled>
                Choose
              </option>
            ) : null}
            {/* A key whose config has gone still shows as what it is. */}
            {row.feedback_key === "" || keys.includes(row.feedback_key) ? null : (
              <option value={row.feedback_key}>{row.feedback_key}</option>
            )}
            {keys.map((key) => (
              <option key={key} value={key}>
                {key}
              </option>
            ))}
          </SelectField>
          <TextField
            label={`Description ${index + 1}`}
            autoComplete="off"
            value={row.description}
            className="min-w-44 flex-[2]"
            onChange={(event) => update(row.row, { description: event.target.value })}
          />
          <label className="mt-5 flex min-h-11 items-center gap-2 text-ink">
            <input
              type="checkbox"
              className="accent-ink"
              checked={row.is_required}
              onChange={(event) => update(row.row, { is_required: event.target.checked })}
            />
            Required
          </label>
          <Button
            className="mt-5"
            aria-label={`Remove rubric item ${index + 1}`}
            onClick={() => {
              onChange(rows.filter((item) => item.row !== row.row));
              // With no key to add, the button is not there: the section stays.
              (addButton.current ?? rubricSection.current)?.focus();
            }}
          >
            Remove
          </Button>
        </div>
      ))}
      {serverError ? (
        <p role="alert" className="font-medium text-accent">
          {serverError}
        </p>
      ) : null}
      {keys.length > 0 ? (
        <div>
          <Button
            ref={addButton}
            className="-ml-2.5"
            onClick={() => {
              const row = newRubricRow();
              focusRow.current = row.row;
              onChange([...rows, row]);
            }}
          >
            Add rubric item
          </Button>
        </div>
      ) : null}
    </section>
  );
}

export function QueueForm({
  workspaceId,
  initial,
  save,
  formLabel,
  saveLabel,
  savingLabel,
  nameRef,
  onCancel,
}: {
  workspaceId: string;
  initial: QueueDraft;
  save: UseMutationResult<Queue, Error, QueueWrite>;
  /** What the form is, for a screen reader's list of landmarks. */
  formLabel: string;
  saveLabel: string;
  savingLabel: string;
  nameRef?: Ref<HTMLInputElement>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState(initial);
  const [errors, setErrors] = useState<QueueDraftErrors>({});
  const datasets = useDatasetOptions(workspaceId, true);
  const change = (next: Partial<QueueDraft>) => setDraft((old) => ({ ...old, ...next }));
  const marked = (field: string) => fieldError(save.error, field);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (save.isPending) {
      return;
    }
    const result = writeFromDraft(draft);
    if (!result.ok) {
      setErrors(result.errors);
      return;
    }
    setErrors({});
    save.mutate(result.write);
  };

  return (
    <form
      noValidate
      aria-label={formLabel}
      onSubmit={submit}
      className="flex max-w-3xl flex-col gap-4 px-5 py-4"
    >
      <TextField
        ref={nameRef}
        label="Name"
        autoComplete="off"
        value={draft.name}
        error={errors.name ?? marked("name")}
        onChange={(event) => change({ name: event.target.value })}
      />
      <TextAreaField
        label="Description (optional)"
        value={draft.description}
        onChange={(event) => change({ description: event.target.value })}
      />
      <TextAreaField
        label="Instructions for reviewers (optional)"
        value={draft.rubric_instructions}
        onChange={(event) => change({ rubric_instructions: event.target.value })}
      />
      <TextField
        label="Reservation, seconds"
        inputMode="numeric"
        mono
        hint="How long a reviewer holds an item before another reviewer can take it."
        value={draft.reservation_seconds}
        error={errors.reservation_seconds ?? marked("reservation_seconds")}
        onChange={(event) => change({ reservation_seconds: event.target.value })}
      />
      <Picker
        label="Default dataset"
        list={datasets}
        value={draft.default_dataset_id}
        noneLabel="None"
        error={marked("default_dataset_id")}
        empty="No dataset yet. A queue does not need one."
        onChange={(default_dataset_id) => change({ default_dataset_id })}
      />
      <RubricEditor
        workspaceId={workspaceId}
        rows={draft.rubric}
        errors={errors.rubric ?? {}}
        serverError={marked("rubric_items") ?? marked("feedback_key")}
        onChange={(rubric) => change({ rubric })}
      />
      <FormFailure error={save.error} fields={MARKED} />
      <div className="-ml-2.5 flex flex-wrap items-center gap-2">
        <Button strong type="submit" aria-disabled={save.isPending}>
          {save.isPending ? savingLabel : saveLabel}
        </Button>
        <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onCancel()}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
