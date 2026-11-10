import type { UseMutationResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, type Ref, useEffect, useRef, useState } from "react";

import { ApiError, describeError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { JsonBlock } from "../../design/json-block.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { RequestLine } from "../evaluators/evaluator-form.tsx";
import { FilterControls } from "../traces/filters-panel.tsx";
import { parseFilterFields } from "../traces/search.ts";
import { type RuleDraft, type RuleDraftErrors, isTargetKind, writeFromDraft } from "./draft.ts";
import {
  type OptionList,
  type Rule,
  type RuleTargetKind,
  type RuleWrite,
  useDatasetOptions,
  useEvaluatorOptions,
  useExperimentOptions,
  useProjectOptions,
} from "./queries.ts";
import { firstControl, useRetryFocus } from "./retry-focus.ts";

/** The fields this form has a control for, so a refusal shows beside it. */
const MARKED = [
  "name",
  "evaluator_id",
  "project_id",
  "dataset_id",
  "sampling_rate",
  "grace_seconds",
];

const TARGET_HELP: Record<RuleTargetKind, string> = {
  project: "The runs of a project as they arrive.",
  dataset: "The runs of every experiment on a dataset (its 1,000 newest) as they arrive.",
  experiment: "Every run of one experiment, past and future.",
};

/** A filter's refusal names the filter, or something deep inside it. */
function filterError(error: unknown): string | null {
  return error instanceof ApiError &&
    error.field !== null &&
    (error.field === "filter" || error.field.startsWith("filter."))
    ? error.message
    : null;
}

/**
 * What the browser sees wrong in the filter's number fields. This form validates by hand,
 * and a number typed only in part reads as an empty value, which would drop that condition.
 */
function filterProblem(fields: HTMLElement | null): string | null {
  for (const control of fields?.querySelectorAll("input") ?? []) {
    if (!control.validity.valid) {
      const label = control.labels?.[0]?.textContent ?? control.name;
      return control.min === ""
        ? `${label}: enter a number.`
        : `${label}: enter a number of ${control.min} or more.`;
    }
  }
  return null;
}

/** A 404 on a save says which of the form's picks is gone. */
function goneField(error: unknown): "evaluator_id" | "project_id" | "dataset_id" | null {
  if (!(error instanceof ApiError) || error.status !== 404) {
    return null;
  }
  if (/evaluator/i.test(error.message)) {
    return "evaluator_id";
  }
  if (/dataset/i.test(error.message)) {
    return "dataset_id";
  }
  return /project|experiment/i.test(error.message) ? "project_id" : null;
}

export function Picker({
  label,
  list,
  value,
  error,
  empty,
  noneLabel,
  focusWhenReady,
  onChange,
}: {
  label: string;
  list: OptionList;
  value: string;
  error: string | null;
  /** What to say, and where to go, when there is nothing to pick. */
  empty: ReactNode;
  /** Present when picking nothing is allowed: the words for that choice. */
  noneLabel?: string;
  /** It is the first control of a dialog: the select takes the focus when it appears. */
  focusWhenReady?: boolean;
  onChange: (id: string) => void;
}) {
  const { query, options } = list;
  const select = useRef<HTMLSelectElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const pressed = useRef(false);
  const last = !query.hasNextPage;
  const retrying = useRetryFocus(!query.isFetching, () => {
    const control = firstControl(box.current);
    // Only now: a tabIndex held all the time would take the initial focus of a dialog.
    if (control === box.current) {
      box.current?.setAttribute("tabindex", "-1");
    }
    return control;
  });

  // Where the dialog left the focus, so someone who has since moved it is not pulled back.
  const openingFocus = useRef<Element | null>(null);
  useEffect(() => {
    openingFocus.current = document.activeElement;
  }, []);
  const ready = !query.isPending && query.data !== undefined;
  useEffect(() => {
    if (focusWhenReady && ready && document.activeElement === openingFocus.current) {
      select.current?.focus();
    }
  }, [focusWhenReady, ready]);

  // Load more goes away with the last page: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (pressed.current && last) {
      pressed.current = false;
      select.current?.focus();
    }
  }, [last]);

  const missing = value !== "" && !options.some((item) => item.id === value);
  const plural = `${label.toLowerCase()}s`;
  return (
    <div ref={box} className="flex flex-col gap-1">
      {/* On the page before it says anything, so changing the target is spoken. */}
      <LiveNote className="-mx-5">
        {query.isPending ? <StateView kind="loading" label={`Loading ${plural} ...`} /> : null}
      </LiveNote>
      {query.isPending ? null : query.data === undefined ? (
        <div className="-mx-5">
          <StateView kind="error" error={query.error} onRetry={retrying(() => query.refetch())} />
        </div>
      ) : options.length === 0 && value === "" ? (
        <>
          <p className="text-muted">{empty}</p>
          {error ? (
            <p role="alert" className="font-medium text-accent">
              {error}
            </p>
          ) : null}
        </>
      ) : (
        <>
          <SelectField
            ref={select}
            label={label}
            required={noneLabel === undefined}
            value={value}
            error={error}
            onChange={(event) => onChange(event.target.value)}
          >
            {noneLabel !== undefined ? (
              <option value="">{noneLabel}</option>
            ) : value === "" ? (
              <option value="" disabled>
                Choose
              </option>
            ) : null}
            {missing ? <option value={value}>{value}</option> : null}
            {options.map((item) => (
              <option key={item.id} value={item.id}>
                {item.name}
              </option>
            ))}
          </SelectField>
          <LiveNote className="-mx-5">
            {query.isError ? (
              <>
                <StaleNote
                  error={query.error}
                  // Load more stays and retries the next page itself.
                  onRetry={query.isFetchNextPageError ? undefined : retrying(() => query.refetch())}
                />
                <div className="px-5">
                  <RequestLine error={query.error} />
                </div>
              </>
            ) : null}
          </LiveNote>
          {query.hasNextPage ? (
            <div>
              <Button
                className="-ml-2.5"
                aria-disabled={query.isFetchingNextPage}
                onClick={() => {
                  if (!query.isFetchingNextPage) {
                    pressed.current = true;
                    void query.fetchNextPage();
                  }
                }}
              >
                {query.isFetchingNextPage ? "Loading ..." : `Load more ${plural}`}
              </Button>
            </div>
          ) : null}
        </>
      )}
    </div>
  );
}

function TargetPicker({
  workspaceId,
  draft,
  error,
  onChange,
}: {
  workspaceId: string;
  draft: RuleDraft;
  error: string | null;
  onChange: (change: Partial<RuleDraft>) => void;
}) {
  const kind = draft.target_kind;
  const projects = useProjectOptions(workspaceId, kind === "project");
  const datasets = useDatasetOptions(workspaceId, kind === "dataset");
  const experiments = useExperimentOptions(workspaceId, kind === "experiment");

  if (kind === "dataset") {
    return (
      <Picker
        label="Dataset"
        list={datasets}
        value={draft.dataset_id}
        error={error}
        empty="This workspace has no dataset yet."
        onChange={(dataset_id) => onChange({ dataset_id })}
      />
    );
  }
  if (kind === "experiment") {
    return (
      <Picker
        label="Experiment"
        list={experiments}
        value={draft.experiment_id}
        error={error}
        empty="This workspace has no experiment yet."
        onChange={(experiment_id) => onChange({ experiment_id })}
      />
    );
  }
  return (
    <Picker
      label="Project"
      list={projects}
      value={draft.project_id}
      error={error}
      empty="This workspace has no tracing project yet."
      onChange={(project_id) => onChange({ project_id })}
    />
  );
}

type RuleFormProps = {
  workspaceId: string;
  initial: RuleDraft;
  save: UseMutationResult<Rule, Error, RuleWrite>;
  saveLabel: string;
  savingLabel: string;
  /** Said beside the buttons: what a save writes. */
  saveNote?: string;
  onCancel: () => void;
  nameRef?: Ref<HTMLInputElement>;
};

/** The form of both a new rule and a stored one: docs/ui.md section 7.11. */
export function RuleForm({
  workspaceId,
  initial,
  save,
  saveLabel,
  savingLabel,
  saveNote,
  onCancel,
  nameRef,
}: RuleFormProps) {
  const [draft, setDraft] = useState(initial);
  const [clientErrors, setClientErrors] = useState<RuleDraftErrors>({});
  const [unreadFilter, setUnreadFilter] = useState<string | null>(null);
  const formElement = useRef<HTMLFormElement>(null);
  const filterFields = useRef<HTMLDivElement>(null);
  const replaced = useRef(false);
  const evaluators = useEvaluatorOptions(workspaceId);
  const change = (fields: Partial<RuleDraft>) => setDraft((current) => ({ ...current, ...fields }));

  const error = save.error;
  const gone = goneField(error);
  const canRetry = error !== null && describeError(error).canRetry;
  const marked = (field: string): string | null =>
    fieldError(error, field) ?? (gone === field && error instanceof Error ? error.message : null);
  const refusedFilter = filterError(error);
  const pointedAt =
    gone !== null ||
    refusedFilter !== null ||
    (error instanceof ApiError && error.field !== null && MARKED.includes(error.field));

  // The form is taller than the window and the button is at its end, so what was refused
  // can be out of view. It comes into view; focus stays where it was: section 2.6.
  useEffect(() => {
    if (error !== null || unreadFilter !== null || Object.keys(clientErrors).length > 0) {
      formElement.current?.querySelector('[role="alert"]')?.scrollIntoView({ block: "center" });
    }
  }, [error, clientErrors, unreadFilter]);

  // Replace goes away once pressed; the first of the fields it opens takes focus.
  useEffect(() => {
    if (replaced.current && draft.stored_filter === null) {
      replaced.current = false;
      filterFields.current?.querySelector<HTMLElement>("input, select")?.focus();
    }
  }, [draft.stored_filter]);

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (save.isPending) {
      return;
    }
    const entries = Object.fromEntries(new FormData(event.currentTarget));
    const result = writeFromDraft(draft, parseFilterFields(entries));
    const problem = filterProblem(filterFields.current);
    setUnreadFilter(problem);
    setClientErrors(result.ok ? {} : result.errors);
    if (result.ok && problem === null) {
      save.mutate(result.write);
    }
  };

  return (
    <form
      ref={formElement}
      onSubmit={submit}
      aria-label={saveLabel}
      className="flex max-w-3xl flex-col gap-4 px-5 py-4"
      noValidate
    >
      <p className="text-muted">Name, Evaluator and a target are required.</p>
      <TextField
        ref={nameRef}
        label="Name"
        required
        autoComplete="off"
        value={draft.name}
        error={marked("name")}
        onChange={(event) => change({ name: event.target.value })}
      />
      <Picker
        label="Evaluator"
        list={evaluators}
        value={draft.evaluator_id}
        error={clientErrors.evaluator_id ?? marked("evaluator_id")}
        empty={
          <>
            A rule runs an evaluator, and this workspace has none yet.{" "}
            <Link
              to="/w/$workspaceId/evaluators/new"
              params={{ workspaceId }}
              className="text-ink underline"
            >
              New evaluator
            </Link>
            .
          </>
        }
        onChange={(evaluator_id) => change({ evaluator_id })}
      />
      <SelectField
        label="Target"
        value={draft.target_kind}
        error={fieldError(error, "target_kind")}
        onChange={(event) => {
          if (isTargetKind(event.target.value)) {
            change({ target_kind: event.target.value });
          }
        }}
      >
        <option value="project">project</option>
        <option value="dataset">dataset</option>
        <option value="experiment">experiment</option>
      </SelectField>
      <p className="text-muted">{TARGET_HELP[draft.target_kind]}</p>
      <TargetPicker
        workspaceId={workspaceId}
        draft={draft}
        error={
          draft.target_kind === "dataset"
            ? (clientErrors.dataset_id ?? marked("dataset_id"))
            : (clientErrors.project_id ?? marked("project_id"))
        }
        onChange={change}
      />
      {draft.target_kind === "experiment" ? null : (
        <p className="text-muted">
          A rule sees runs received from now on. Backfill reaches past ones, at most 400 days, not
          ending in the future.
        </p>
      )}
      <div className="flex flex-wrap gap-3">
        <TextField
          label="Sampling rate"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="decimal"
          mono
          autoComplete="off"
          value={draft.sampling_rate}
          error={clientErrors.sampling_rate ?? marked("sampling_rate")}
          onChange={(event) => change({ sampling_rate: event.target.value })}
        />
        <TextField
          label="Grace period (seconds)"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={draft.grace_seconds}
          error={clientErrors.grace_seconds ?? marked("grace_seconds")}
          onChange={(event) => change({ grace_seconds: event.target.value })}
        />
      </div>
      <p className="text-muted">
        Sampling takes above 0, up to 1. A run is evaluated once it has been quiet for the grace
        period, 0 to 3,600 seconds.
      </p>
      <label className="flex min-h-11 items-center gap-2">
        <input
          type="checkbox"
          className="accent-ink"
          checked={draft.enabled}
          onChange={(event) => change({ enabled: event.target.checked })}
        />
        Enabled
      </label>
      <section aria-label="Filter" className="flex flex-col gap-3">
        <h2 className="text-label font-medium text-muted">Filter</h2>
        <p className="text-muted">
          Without a filter, the rule evaluates root runs only. With one, it evaluates every run that
          matches, root or child. Rules cannot use full-text search.
        </p>
        {(unreadFilter ?? refusedFilter) ? (
          <p role="alert" className="font-medium text-accent">
            {unreadFilter ?? refusedFilter}
          </p>
        ) : null}
        {draft.stored_filter === null ? (
          <div ref={filterFields}>
            <FilterControls fields={draft.filter} />
          </div>
        ) : (
          <>
            <JsonBlock label="Stored filter" text={draft.stored_filter} />
            <p className="text-muted">
              This filter was written through the API and these fields cannot show it. Saving keeps
              it as it is.
            </p>
            <div>
              <Button
                className="-ml-2.5"
                onClick={() => {
                  replaced.current = true;
                  change({ stored_filter: null });
                }}
              >
                Replace it with fields
              </Button>
            </div>
          </>
        )}
      </section>
      {pointedAt ? <RequestLine error={error} /> : <FormFailure error={error} />}
      {saveNote ? <p className="text-muted">{saveNote}</p> : null}
      <div className="flex flex-wrap justify-end gap-2">
        <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onCancel()}>
          Cancel
        </Button>
        <Button strong type="submit" aria-disabled={save.isPending}>
          {save.isPending ? savingLabel : canRetry ? "Try again" : saveLabel}
        </Button>
      </div>
    </form>
  );
}
