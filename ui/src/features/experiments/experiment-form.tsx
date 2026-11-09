import type { UseMutationResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";

import { ApiError, describeError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { useDataset, useVersions } from "../datasets/queries.ts";
import { CredentialField, RequestLine } from "../evaluators/evaluator-form.tsx";
import { MessagesField } from "../evaluators/messages-field.tsx";
import { useCredentials } from "../evaluators/queries.ts";
import { useDatasetOptions, useEvaluatorOptions } from "../rules/queries.ts";
import { useRetryFocus } from "../rules/retry-focus.ts";
import { Picker } from "../rules/rule-form.tsx";
import { type ExperimentDraft, type ExperimentDraftErrors, writeFromDraft } from "./draft.ts";
import type { Experiment, ExperimentCreate } from "./queries.ts";

const CREDENTIAL_FIELD = "target.provider_credential_id";

/** The fields this form has a control for, so a refusal shows beside it. */
const MARKED = [
  "name",
  "dataset_id",
  "dataset_version",
  "dataset_tag",
  "splits",
  CREDENTIAL_FIELD,
  "target.model",
  "target.messages",
  "target.temperature",
  "target.max_tokens",
  "evaluator_ids",
  "repetitions",
  "max_concurrency",
];
const ROW_FIELD = /^target\.messages\[\d+\]\.content$/;
const EVALUATOR_FIELD = /^evaluator_ids\[\d+\]$/;

const isMarked = (field: string): boolean =>
  MARKED.includes(field) || ROW_FIELD.test(field) || EVALUATOR_FIELD.test(field);

/** A 404 on a start says which of the form's picks is gone. */
function goneField(
  error: unknown,
): "dataset_id" | typeof CREDENTIAL_FIELD | "evaluator_ids" | null {
  if (!(error instanceof ApiError) || error.status !== 404) {
    return null;
  }
  if (/evaluator/i.test(error.message)) {
    return "evaluator_ids";
  }
  if (/credential/i.test(error.message)) {
    return CREDENTIAL_FIELD;
  }
  return /dataset/i.test(error.message) ? "dataset_id" : null;
}

function FieldProblem({ text }: { text: string | null | undefined }) {
  return text ? (
    <p role="alert" className="font-medium text-accent">
      {text}
    </p>
  ) : null;
}

function LoadMore({
  label,
  loading,
  onPress,
}: {
  label: string;
  loading: boolean;
  onPress: () => void;
}) {
  return (
    <div>
      <Button className="-ml-2.5" aria-disabled={loading} onClick={() => !loading && onPress()}>
        {loading ? "Loading ..." : label}
      </Button>
    </div>
  );
}

function VersionField({
  workspaceId,
  datasetId,
  value,
  error,
  onChange,
}: {
  workspaceId: string;
  datasetId: string;
  value: string;
  error: string | null;
  onChange: (version: string) => void;
}) {
  const { versions, rows } = useVersions(workspaceId, datasetId);
  const select = useRef<HTMLSelectElement>(null);
  const pressed = useRef(false);
  const last = !versions.hasNextPage;

  // Load more goes away with the last page: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (pressed.current && last) {
      pressed.current = false;
      select.current?.focus();
    }
  }, [last]);

  if (versions.isPending) {
    return <p className="text-muted">Version: loading ...</p>;
  }
  if (versions.data === undefined) {
    return (
      <div className="-mx-5">
        <StateView kind="error" error={versions.error} onRetry={() => versions.refetch()} />
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-1">
      <SelectField
        ref={select}
        label="Version or tag"
        value={value}
        error={error}
        onChange={(event) => onChange(event.target.value)}
      >
        <option value="">Latest</option>
        {rows.flatMap((row) => [
          <option key={row.version} value={`version:${row.version}`}>
            Version {row.version}
          </option>,
          ...row.tags
            .filter((tag) => tag !== "latest")
            .map((tag) => (
              <option key={`tag:${tag}`} value={`tag:${tag}`}>
                Tag {tag} (version {row.version})
              </option>
            )),
        ])}
      </SelectField>
      {versions.hasNextPage ? (
        <LoadMore
          label="Load more versions"
          loading={versions.isFetchingNextPage}
          onPress={() => {
            pressed.current = true;
            void versions.fetchNextPage();
          }}
        />
      ) : null}
    </div>
  );
}

function SplitsField({
  workspaceId,
  datasetId,
  value,
  error,
  onChange,
}: {
  workspaceId: string;
  datasetId: string;
  value: string[];
  error: string | null;
  onChange: (splits: string[]) => void;
}) {
  const dataset = useDataset(workspaceId, datasetId);
  const box = useRef<HTMLDivElement>(null);
  // Try again goes away once pressed: section 2.6. With no splits to tick, the form holds focus.
  const retrying = useRetryFocus(
    !dataset.isFetching,
    () =>
      box.current?.querySelector<HTMLElement>("input") ??
      box.current?.closest("form")?.querySelector<HTMLElement>("select") ??
      null,
  );
  const splits = dataset.data?.value.splits ?? [];
  let content: ReactNode = null;
  if (dataset.isPending) {
    content = <p className="text-muted">Splits: loading ...</p>;
  } else if (dataset.data === undefined) {
    // Nothing else would say so, and a run would then go over every example.
    content = (
      <>
        <p className="text-label text-muted">Splits</p>
        <div className="-mx-5">
          <StateView
            kind="error"
            error={dataset.error}
            onRetry={retrying(() => dataset.refetch())}
          />
        </div>
      </>
    );
  } else if (splits.length > 0 || error) {
    content = (
      <fieldset className="flex flex-col gap-1">
        <legend className="text-label text-muted">Splits</legend>
        <p className="text-muted">With none ticked, it runs every example of the version.</p>
        {splits.map((split) => (
          <label key={split} className="flex min-h-11 items-center gap-2">
            <input
              type="checkbox"
              className="accent-ink"
              checked={value.includes(split)}
              onChange={(event) =>
                onChange(
                  event.target.checked
                    ? [...value, split]
                    : value.filter((other) => other !== split),
                )
              }
            />
            <span className="font-mono text-label wrap-anywhere">{split}</span>
          </label>
        ))}
        <FieldProblem text={error} />
      </fieldset>
    );
  }
  return (
    <div ref={box} className="flex flex-col gap-1 empty:hidden">
      {content}
    </div>
  );
}

function EvaluatorsField({
  workspaceId,
  value,
  error,
  onChange,
}: {
  workspaceId: string;
  value: string[];
  error: string | null;
  onChange: (ids: string[]) => void;
}) {
  const { query, options } = useEvaluatorOptions(workspaceId);
  const box = useRef<HTMLFieldSetElement>(null);
  const pressed = useRef(false);
  const last = !query.hasNextPage;

  // Load more goes away with the last page: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (pressed.current && last) {
      pressed.current = false;
      box.current?.querySelector("input")?.focus();
    }
  }, [last]);

  return (
    <fieldset ref={box} className="flex flex-col gap-1">
      <legend className="text-label text-muted">Evaluators</legend>
      {query.isPending ? (
        <p className="text-muted">Loading evaluators ...</p>
      ) : query.data === undefined ? (
        <div className="-mx-5">
          <StateView kind="error" error={query.error} onRetry={() => query.refetch()} />
        </div>
      ) : options.length === 0 ? (
        <p className="text-muted">
          This workspace has no evaluators, so its runs would not be scored.
        </p>
      ) : (
        <>
          <p className="text-muted">
            At most 10, each pinned at its current revision. Every run is scored by each one.
          </p>
          {options.map((item) => (
            <label key={item.id} className="flex min-h-11 items-center gap-2">
              <input
                type="checkbox"
                className="accent-ink"
                checked={value.includes(item.id)}
                onChange={(event) =>
                  onChange(
                    event.target.checked
                      ? [...value, item.id]
                      : value.filter((other) => other !== item.id),
                  )
                }
              />
              <span className="wrap-anywhere">{item.name}</span>
            </label>
          ))}
        </>
      )}
      {query.hasNextPage ? (
        <LoadMore
          label="Load more evaluators"
          loading={query.isFetchingNextPage}
          onPress={() => {
            pressed.current = true;
            void query.fetchNextPage();
          }}
        />
      ) : null}
      <FieldProblem text={error} />
    </fieldset>
  );
}

type ExperimentFormProps = {
  workspaceId: string;
  initial: ExperimentDraft;
  save: UseMutationResult<Experiment, Error, ExperimentCreate>;
  onCancel: () => void;
};

/** The form that starts an experiment on orrery's runner: docs/ui.md section 7.12. */
export function ExperimentForm({ workspaceId, initial, save, onCancel }: ExperimentFormProps) {
  const [draft, setDraft] = useState(initial);
  const [clientErrors, setClientErrors] = useState<ExperimentDraftErrors>({});
  const [sentRows, setSentRows] = useState<readonly number[]>([]);
  // A model that was filled in follows the credential; one that was typed stays.
  const modelTyped = useRef(false);
  const formElement = useRef<HTMLFormElement>(null);
  const datasets = useDatasetOptions(workspaceId, true);
  const credentials = useCredentials(workspaceId);
  const change = (fields: Partial<ExperimentDraft>) =>
    setDraft((current) => ({ ...current, ...fields }));

  const error = save.error;
  const gone = goneField(error);
  const canRetry = error !== null && describeError(error).canRetry;
  const taken = error instanceof ApiError && error.status === 409 ? error.message : null;
  const marked = (field: string): string | null =>
    fieldError(error, field) ?? (gone === field && error instanceof Error ? error.message : null);
  const pointedAt =
    gone !== null ||
    taken !== null ||
    (error instanceof ApiError && error.field !== null && isMarked(error.field));
  const anyEvaluatorError =
    error instanceof ApiError && error.field !== null && EVALUATOR_FIELD.test(error.field)
      ? error.message
      : marked("evaluator_ids");

  // The form is taller than the window and the button is at its end, so what was refused
  // can be out of view. It comes into view; focus stays where it was: section 2.6.
  useEffect(() => {
    if (error !== null || Object.keys(clientErrors).length > 0) {
      formElement.current?.querySelector('[role="alert"]')?.scrollIntoView({ block: "center" });
    }
  }, [error, clientErrors]);

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (save.isPending) {
      return;
    }
    const result = writeFromDraft(draft);
    setClientErrors(result.ok ? {} : result.errors);
    if (result.ok) {
      setSentRows(draft.messages.map((row) => row.rowId));
      save.mutate(result.write);
    }
  };

  const noDatasets: ReactNode = (
    <>
      An experiment runs over a dataset, and this workspace has none yet.{" "}
      <Link to="/w/$workspaceId/datasets" params={{ workspaceId }} className="text-ink underline">
        Datasets
      </Link>
      .
    </>
  );

  return (
    <form
      ref={formElement}
      onSubmit={submit}
      aria-label="Start experiment"
      className="flex max-w-3xl flex-col gap-4 px-5 py-4"
      noValidate
    >
      <p className="text-muted">Dataset, Credential, Model and a user message are required.</p>
      <TextField
        label="Name"
        autoComplete="off"
        value={draft.name}
        placeholder="The dataset's name and a random suffix"
        error={marked("name") ?? taken}
        onChange={(event) => change({ name: event.target.value })}
      />
      <Picker
        label="Dataset"
        list={datasets}
        value={draft.dataset_id}
        error={clientErrors.dataset_id ?? marked("dataset_id")}
        empty={noDatasets}
        onChange={(dataset_id) => change({ dataset_id, version: "", splits: [] })}
      />
      {draft.dataset_id === "" ? null : (
        <>
          <VersionField
            key={`version:${draft.dataset_id}`}
            workspaceId={workspaceId}
            datasetId={draft.dataset_id}
            value={draft.version}
            error={marked("dataset_version") ?? marked("dataset_tag")}
            onChange={(version) => change({ version })}
          />
          <SplitsField
            key={`splits:${draft.dataset_id}`}
            workspaceId={workspaceId}
            datasetId={draft.dataset_id}
            value={draft.splits}
            error={marked("splits")}
            onChange={(splits) => change({ splits })}
          />
        </>
      )}
      <section aria-label="Chat target" className="flex flex-col gap-3">
        <h2 className="text-label font-medium text-muted">Chat target</h2>
        <p className="text-muted">One chat completion per example and repetition.</p>
        <CredentialField
          workspaceId={workspaceId}
          value={draft.credential_id}
          error={clientErrors[CREDENTIAL_FIELD] ?? marked(CREDENTIAL_FIELD)}
          purpose="An experiment calls a model with a provider credential, and this workspace has none yet."
          onChange={(credential_id) => {
            const chosen = credentials.data?.items.find((item) => item.id === credential_id);
            change({
              credential_id,
              model: modelTyped.current ? draft.model : (chosen?.default_model ?? ""),
            });
          }}
        />
        <TextField
          label="Model"
          mono
          autoComplete="off"
          spellCheck={false}
          value={draft.model}
          error={marked("target.model")}
          onChange={(event) => {
            modelTyped.current = event.target.value.trim() !== "";
            change({ model: event.target.value });
          }}
        />
        <MessagesField
          messages={draft.messages}
          fieldPrefix="target.messages"
          headingLevel={3}
          sentRows={sentRows}
          error={error}
          onChange={(messages) => change({ messages })}
        >
          One message must be from the user. Variables are written{" "}
          <span className="font-mono text-label">{"{{ path }}"}</span> and start with inputs or
          metadata. An example without a value for one gets an errored run.
        </MessagesField>
        <div className="flex flex-wrap gap-3">
          <TextField
            label="Temperature"
            className="min-w-40 flex-[1_1_180px]"
            inputMode="decimal"
            mono
            autoComplete="off"
            value={draft.temperature}
            error={clientErrors["target.temperature"] ?? marked("target.temperature")}
            onChange={(event) => change({ temperature: event.target.value })}
          />
          <TextField
            label="Max tokens"
            className="min-w-40 flex-[1_1_180px]"
            inputMode="numeric"
            mono
            autoComplete="off"
            value={draft.max_tokens}
            error={clientErrors["target.max_tokens"] ?? marked("target.max_tokens")}
            onChange={(event) => change({ max_tokens: event.target.value })}
          />
        </div>
      </section>
      <EvaluatorsField
        workspaceId={workspaceId}
        value={draft.evaluator_ids}
        error={anyEvaluatorError}
        onChange={(evaluator_ids) => change({ evaluator_ids })}
      />
      <div className="flex flex-wrap gap-3">
        <TextField
          label="Repetitions"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={draft.repetitions}
          error={clientErrors.repetitions ?? marked("repetitions")}
          onChange={(event) => change({ repetitions: event.target.value })}
        />
        <TextField
          label="Concurrency"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={draft.max_concurrency}
          error={clientErrors.max_concurrency ?? marked("max_concurrency")}
          onChange={(event) => change({ max_concurrency: event.target.value })}
        />
      </div>
      <p className="text-muted">Repetitions 1 to 10 per example. Concurrency 1 to 100 at once.</p>
      {pointedAt ? <RequestLine error={error} /> : <FormFailure error={error} />}
      <div className="flex flex-wrap justify-end gap-2">
        <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onCancel()}>
          Cancel
        </Button>
        <Button strong type="submit" aria-disabled={save.isPending}>
          {save.isPending
            ? "Starting ..."
            : canRetry
              ? "Try again (spends money through the credential)"
              : "Start experiment (spends money through the credential)"}
        </Button>
      </div>
    </form>
  );
}
