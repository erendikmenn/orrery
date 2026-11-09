import type { UseMutationResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, type Ref, useEffect, useRef, useState } from "react";

import { ApiError, describeError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import {
  FIELD_CONTROL,
  FormFailure,
  SelectField,
  TextField,
  fieldError,
} from "../../design/field.tsx";
import { JsonField } from "../../design/json-field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import {
  type CodeDraft,
  type Draft,
  type DraftErrors,
  type DraftKind,
  type JudgeDraft,
  type MessageDraft,
  newMessage,
  writeFromDraft,
} from "./draft.ts";
import { type Evaluator, type EvaluatorWrite, useCredentials } from "./queries.ts";
import { TestDialog, type TestTarget } from "./test-dialog.tsx";

const SOURCE_LIMIT = 65_536;
const SCHEMA_FIELD = "config.output_schema";

/** The fields this kind's form has a control for, so a refusal shows beside it. */
const MARKED: Record<DraftKind, readonly string[]> = {
  llm_judge: [
    "name",
    "description",
    "provider_credential_id",
    "config.messages",
    "config.comment_field",
    "config.model",
    "config.temperature",
    "config.max_tokens",
    "config.response_format",
  ],
  code: [
    "name",
    "description",
    "config.source",
    "config.timeout_seconds",
    "config.memory_mb",
    "feedback_keys",
  ],
};

/** What the contract requires of each kind, said once above the fields. */
const REQUIRED_NOTE: Record<DraftKind, string> = {
  llm_judge: "Name, Output schema, Model and Credential are required.",
  code: "Name, Source and Feedback keys are required.",
};

const ROW_FIELD = /^config\.messages\[\d+\]\.content$/;
const KEY_FIELD = /^feedback_keys\[\d+\]$/;

/** Whether the refusal has a control of its own in this form. */
function markedField(error: unknown, kind: DraftKind): string | null {
  if (!(error instanceof ApiError) || error.field === null) {
    return null;
  }
  const { field } = error;
  if (
    MARKED[kind].includes(field) ||
    (kind === "llm_judge" && (ROW_FIELD.test(field) || underSchema(field))) ||
    (kind === "code" && KEY_FIELD.test(field))
  ) {
    return field;
  }
  return null;
}

const underSchema = (field: string) =>
  field === SCHEMA_FIELD || field.startsWith(`${SCHEMA_FIELD}.`);

/** A 404 on a save names the credential, the one thing a form can point at that is gone. */
function goneCredential(error: unknown): string | null {
  return error instanceof ApiError && error.status === 404 && /credential/i.test(error.message)
    ? error.message
    : null;
}

/** The id every error view shows, under a refusal already shown beside its control. */
export function RequestLine({ error }: { error: unknown }) {
  const { requestId } = describeError(error);
  return requestId ? (
    <p className="text-muted">
      Request id <MonoValue>{requestId}</MonoValue>
    </p>
  ) : null;
}

function CredentialField({
  workspaceId,
  value,
  error,
  onChange,
}: {
  workspaceId: string;
  value: string;
  error: string | null;
  onChange: (id: string) => void;
}) {
  const credentials = useCredentials(workspaceId);
  const items = credentials.data?.items;

  if (credentials.isPending) {
    return (
      <p className="text-muted">
        Credential: <span>loading ...</span>
      </p>
    );
  }
  if (items === undefined) {
    return (
      <div className="-mx-5">
        <StateView kind="error" error={credentials.error} onRetry={() => credentials.refetch()} />
      </div>
    );
  }
  if (items.length === 0 && value === "") {
    return (
      <div className="flex flex-col gap-1">
        <p className="text-muted">
          An LLM judge calls a model with a provider credential, and this workspace has none yet.{" "}
          <Link
            to="/w/$workspaceId/settings/credentials"
            params={{ workspaceId }}
            className="text-ink underline"
          >
            Add one in Settings
          </Link>
          .
        </p>
        {error ? (
          <p role="alert" className="font-medium text-accent">
            {error}
          </p>
        ) : null}
      </div>
    );
  }

  const missing = value !== "" && !items.some((item) => item.id === value);
  return (
    <SelectField
      label="Credential"
      required
      value={value}
      error={error}
      onChange={(event) => onChange(event.target.value)}
    >
      {value === "" ? (
        <option value="" disabled>
          Choose a credential
        </option>
      ) : null}
      {missing ? <option value={value}>{value}</option> : null}
      {items.map((item) => (
        <option key={item.id} value={item.id}>
          {item.name}
        </option>
      ))}
    </SelectField>
  );
}

function JudgeFields({
  workspaceId,
  judge,
  onChange,
  clientErrors,
  error,
  sentRows,
}: {
  workspaceId: string;
  judge: JudgeDraft;
  onChange: (judge: JudgeDraft) => void;
  clientErrors: DraftErrors;
  error: unknown;
  /** The messages of the last save, in order: a refusal names a message by its place then. */
  sentRows: readonly number[];
}) {
  const set = <Key extends keyof JudgeDraft>(key: Key, value: JudgeDraft[Key]) =>
    onChange({ ...judge, [key]: value });
  const setMessage = (rowId: number, change: Partial<MessageDraft>) =>
    set(
      "messages",
      judge.messages.map((row) => (row.rowId === rowId ? { ...row, ...change } : row)),
    );

  const addMessage = useRef<HTMLButtonElement>(null);

  const schemaError =
    clientErrors[SCHEMA_FIELD] ??
    (error instanceof ApiError && error.field !== null && underSchema(error.field)
      ? error.message
      : null);

  return (
    <>
      <section aria-label="Messages" className="flex flex-col gap-3">
        <h2 className="text-label font-medium text-muted">Messages</h2>
        <p className="text-muted">
          One message must be from the user. Variables are written{" "}
          <span className="font-mono text-label">{"{{ path }}"}</span> and start with inputs,
          outputs, metadata or reference_outputs. The server checks them when you save.
        </p>
        {judge.messages.map((row, index) => (
          <div key={row.rowId} className="flex flex-col gap-2">
            <div className="flex flex-wrap items-end gap-2">
              <label className="flex flex-col gap-1 text-label text-muted">
                Role of message {index + 1}
                <select
                  value={row.role}
                  onChange={(event) =>
                    setMessage(row.rowId, { role: event.target.value as MessageDraft["role"] })
                  }
                  className={FIELD_CONTROL}
                >
                  <option value="system">system</option>
                  <option value="user">user</option>
                  <option value="assistant">assistant</option>
                </select>
              </label>
              {judge.messages.length > 1 ? (
                <Button
                  onClick={() => {
                    // This button goes away with its row: section 2.6 of docs/ui.md.
                    addMessage.current?.focus();
                    set(
                      "messages",
                      judge.messages.filter((other) => other.rowId !== row.rowId),
                    );
                  }}
                >
                  Remove message {index + 1}
                </Button>
              ) : null}
            </div>
            <JsonField
              label={`Content of message ${index + 1}`}
              value={row.content}
              rows={4}
              error={fieldError(error, `config.messages[${sentRows.indexOf(row.rowId)}].content`)}
              onChange={(event) => setMessage(row.rowId, { content: event.target.value })}
            />
          </div>
        ))}
        {fieldError(error, "config.messages") ? (
          <p role="alert" className="font-medium text-accent">
            {fieldError(error, "config.messages")}
          </p>
        ) : null}
        <div>
          <Button
            ref={addMessage}
            strong
            className="-ml-2.5"
            onClick={() => set("messages", [...judge.messages, newMessage()])}
          >
            Add message
          </Button>
        </div>
      </section>

      <JsonField
        label="Output schema"
        required
        hint="A JSON schema object of 1 to 20 properties. Each property is a feedback key."
        rows={8}
        value={judge.output_schema}
        error={schemaError}
        onChange={(event) => set("output_schema", event.target.value)}
      />
      <TextField
        label="Comment field"
        mono
        autoComplete="off"
        spellCheck={false}
        value={judge.comment_field}
        error={fieldError(error, "config.comment_field")}
        onChange={(event) => set("comment_field", event.target.value)}
      />
      <div className="flex flex-wrap gap-3">
        <TextField
          label="Model"
          className="min-w-40 flex-[2_1_240px]"
          required
          mono
          autoComplete="off"
          spellCheck={false}
          value={judge.model}
          error={fieldError(error, "config.model")}
          onChange={(event) => set("model", event.target.value)}
        />
        <TextField
          label="Temperature"
          className="min-w-28 flex-[1_1_120px]"
          inputMode="decimal"
          mono
          autoComplete="off"
          value={judge.temperature}
          error={clientErrors["config.temperature"] ?? fieldError(error, "config.temperature")}
          onChange={(event) => set("temperature", event.target.value)}
        />
        <TextField
          label="Max tokens"
          className="min-w-28 flex-[1_1_120px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={judge.max_tokens}
          error={clientErrors["config.max_tokens"] ?? fieldError(error, "config.max_tokens")}
          onChange={(event) => set("max_tokens", event.target.value)}
        />
      </div>
      <p className="text-muted">Temperature takes 0 to 2. Max tokens defaults to 1,024.</p>
      <SelectField
        label="Response format"
        value={judge.response_format}
        error={fieldError(error, "config.response_format")}
        onChange={(event) =>
          set("response_format", event.target.value as JudgeDraft["response_format"])
        }
      >
        <option value="json_schema">json_schema</option>
        <option value="json_object">json_object</option>
      </SelectField>
      <CredentialField
        workspaceId={workspaceId}
        value={judge.provider_credential_id}
        error={fieldError(error, "provider_credential_id") ?? goneCredential(error)}
        onChange={(id) => set("provider_credential_id", id)}
      />
    </>
  );
}

/** A refusal of the whole list, or of one key of it: the list is one field here. */
function keysError(error: unknown): string | null {
  return error instanceof ApiError && error.field !== null && KEY_FIELD.test(error.field)
    ? error.message
    : fieldError(error, "feedback_keys");
}

function CodeFields({
  code,
  onChange,
  clientErrors,
  error,
}: {
  code: CodeDraft;
  onChange: (code: CodeDraft) => void;
  clientErrors: DraftErrors;
  error: unknown;
}) {
  const set = <Key extends keyof CodeDraft>(key: Key, value: CodeDraft[Key]) =>
    onChange({ ...code, [key]: value });
  return (
    <>
      <p>
        Code runs in the worker, in a separate process with a time and memory limit.{" "}
        <span className="font-medium">This is not a security boundary</span>: it prevents accidents,
        not attacks, so run only code you trust.
      </p>
      <JsonField
        label="Source"
        required
        hint={`Python that defines evaluate(run, example). At most ${SOURCE_LIMIT.toLocaleString("en-US")} characters.`}
        rows={14}
        value={code.source}
        error={fieldError(error, "config.source")}
        onChange={(event) => set("source", event.target.value)}
      />
      <div className="flex flex-wrap gap-3">
        <TextField
          label="Timeout (seconds)"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={code.timeout_seconds}
          error={
            clientErrors["config.timeout_seconds"] ?? fieldError(error, "config.timeout_seconds")
          }
          onChange={(event) => set("timeout_seconds", event.target.value)}
        />
        <TextField
          label="Memory (MB)"
          className="min-w-40 flex-[1_1_180px]"
          inputMode="numeric"
          mono
          autoComplete="off"
          value={code.memory_mb}
          error={clientErrors["config.memory_mb"] ?? fieldError(error, "config.memory_mb")}
          onChange={(event) => set("memory_mb", event.target.value)}
        />
      </div>
      <p className="text-muted">Defaults are 30 seconds and 512 MB.</p>
      <TextField
        label="Feedback keys"
        required
        mono
        autoComplete="off"
        spellCheck={false}
        value={code.feedback_keys}
        error={keysError(error)}
        onChange={(event) => set("feedback_keys", event.target.value)}
      />
      <p className="text-muted">Comma separated. The keys the code may return, 1 to 20.</p>
    </>
  );
}

type EvaluatorFormProps = {
  workspaceId: string;
  initial: Draft;
  /** On a stored evaluator the kind cannot change. */
  lockedKind: boolean;
  save: UseMutationResult<Evaluator, Error, EvaluatorWrite>;
  saveLabel: string;
  savingLabel: string;
  /** Said beside the buttons: what a save writes. */
  saveNote?: string;
  onCancel: () => void;
  nameRef?: Ref<HTMLInputElement>;
};

/** The form of both a new evaluator and a new revision: docs/ui.md section 7.10. */
export function EvaluatorForm({
  workspaceId,
  initial,
  lockedKind,
  save,
  saveLabel,
  savingLabel,
  saveNote,
  onCancel,
  nameRef,
}: EvaluatorFormProps) {
  const [draft, setDraft] = useState(initial);
  const [clientErrors, setClientErrors] = useState<DraftErrors>({});
  const [testing, setTesting] = useState<TestTarget | null>(null);
  const [sentRows, setSentRows] = useState<readonly number[]>([]);
  const error = save.error;
  const set = <Key extends keyof Draft>(key: Key, value: Draft[Key]) =>
    setDraft((current) => ({ ...current, [key]: value }));
  const canRetry = error !== null && describeError(error).canRetry;
  const formElement = useRef<HTMLFormElement>(null);

  // The form is taller than the window and the button is at its end, so what was refused
  // can be out of view. It comes into view; focus stays where it was: section 2.6.
  useEffect(() => {
    if (error !== null || Object.keys(clientErrors).length > 0) {
      formElement.current?.querySelector('[role="alert"]')?.scrollIntoView({ block: "center" });
    }
  }, [error, clientErrors]);

  const taken = error instanceof ApiError && error.status === 409 ? error.message : null;
  const marked = markedField(error, draft.kind);
  const pointedAt = marked !== null || taken !== null || goneCredential(error) !== null;

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (save.isPending) {
      return;
    }
    const result = writeFromDraft(draft);
    if (result.ok) {
      setClientErrors({});
      setSentRows(draft.judge.messages.map((row) => row.rowId));
      save.mutate(result.write);
    } else {
      setClientErrors(result.errors);
    }
  };

  const openTest = () => {
    const result = writeFromDraft(draft);
    if (result.ok) {
      setClientErrors({});
      setTesting({ evaluator: result.write });
    } else {
      setClientErrors(result.errors);
    }
  };

  return (
    <>
      <form
        ref={formElement}
        onSubmit={submit}
        aria-label={saveLabel}
        className="flex max-w-3xl flex-col gap-4 px-5 py-4"
        noValidate
      >
        <p className="text-muted">{REQUIRED_NOTE[draft.kind]}</p>
        <TextField
          ref={nameRef}
          label="Name"
          required
          autoComplete="off"
          value={draft.name}
          error={taken ?? fieldError(error, "name")}
          onChange={(event) => set("name", event.target.value)}
        />
        <TextField
          label="Description"
          autoComplete="off"
          value={draft.description}
          error={fieldError(error, "description")}
          onChange={(event) => set("description", event.target.value)}
        />
        {lockedKind ? (
          <p className="text-muted">
            Kind <span className="font-mono text-label text-ink">{draft.kind}</span>. It cannot
            change after creation.
          </p>
        ) : (
          <label className="flex flex-col gap-1 text-label text-muted">
            Kind
            <select
              value={draft.kind}
              onChange={(event) => set("kind", event.target.value as DraftKind)}
              className={FIELD_CONTROL}
            >
              <option value="llm_judge">llm_judge</option>
              <option value="code">code</option>
            </select>
          </label>
        )}
        {draft.kind === "llm_judge" ? (
          <JudgeFields
            workspaceId={workspaceId}
            judge={draft.judge}
            onChange={(judge) => set("judge", judge)}
            clientErrors={clientErrors}
            error={error}
            sentRows={sentRows}
          />
        ) : (
          <CodeFields
            code={draft.code}
            onChange={(code) => set("code", code)}
            clientErrors={clientErrors}
            error={error}
          />
        )}
        {pointedAt ? <RequestLine error={error} /> : <FormFailure error={error} />}
        {saveNote ? <p className="text-muted">{saveNote}</p> : null}
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onCancel()}>
            Cancel
          </Button>
          <Button onClick={openTest}>Test this definition</Button>
          <Button strong type="submit" aria-disabled={save.isPending}>
            {save.isPending ? savingLabel : canRetry ? "Try again" : saveLabel}
          </Button>
        </div>
      </form>
      {testing ? (
        <TestDialog
          workspaceId={workspaceId}
          target={testing}
          kind={draft.kind}
          onClose={() => setTesting(null)}
        />
      ) : null}
    </>
  );
}
