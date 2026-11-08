import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import { type ExactJson, exactJson, exactMember } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { ConfirmDialog, Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { JsonField } from "../../design/json-field.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "./fact.tsx";
import { formText, jsonErrors, seedText } from "./json-input.ts";
import { type Dataset, afterDatasetWrite } from "./queries.ts";

type DatasetUpdate = components["schemas"]["DatasetUpdate"];

const JSON_FIELDS = ["inputs_schema", "outputs_schema", "metadata"] as const;
const SCHEMA_HINT = "Optional. Stored and shown, not enforced.";

function EditDatasetDialog({
  workspaceId,
  exact,
  onClose,
}: {
  workspaceId: string;
  exact: ExactJson<Dataset>;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const dataset = exact.value;
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const seed = {
    inputs_schema: seedText(exactMember(exact, "inputs_schema")),
    outputs_schema: seedText(exactMember(exact, "outputs_schema")),
    metadata: seedText(exactMember(exact, "metadata")),
  };

  const update = useMutation({
    mutationFn: (body: DatasetUpdate) =>
      inWorkspace(workspaceId).patch("/datasets/{dataset_id}", {
        path: { dataset_id: dataset.id },
        body,
        contentType: "application/merge-patch+json",
      }),
    onSuccess: () => {
      afterDatasetWrite(queryClient, workspaceId, dataset.id);
      onClose();
    },
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (update.isPending) {
      return;
    }
    const form = new FormData(event.currentTarget);
    const errors = jsonErrors(form, JSON_FIELDS);
    setFieldErrors(errors);
    if (Object.keys(errors).length > 0) {
      return;
    }
    const body: DatasetUpdate = {};
    const name = formText(form, "name");
    if (name !== dataset.name) {
      body.name = name;
    }
    const description = formText(form, "description");
    if (description !== (dataset.description ?? "")) {
      body.description = description === "" ? null : description;
    }
    for (const field of JSON_FIELDS) {
      const text = formText(form, field);
      if (text !== seed[field]) {
        if (field === "metadata") {
          body.metadata = exactJson<DatasetUpdate["metadata"]>(text === "" ? "{}" : text);
        } else {
          body[field] =
            text === "" ? null : exactJson<NonNullable<DatasetUpdate[typeof field]>>(text);
        }
      }
    }
    if (Object.keys(body).length === 0) {
      onClose();
      return;
    }
    update.mutate(body);
  };

  const error = update.error;
  const taken = error instanceof ApiError && error.status === 409 ? error.message : null;
  const canRetry = error !== null && describeError(error).canRetry;

  return (
    <Dialog title="Edit dataset" onClose={onClose}>
      <form aria-label="Edit dataset" onSubmit={submit} className="flex flex-col gap-3" noValidate>
        <TextField
          label="Name"
          name="name"
          required
          defaultValue={dataset.name}
          autoComplete="off"
          error={taken ?? fieldError(error, "name")}
        />
        <TextField
          label="Description"
          name="description"
          defaultValue={dataset.description ?? ""}
          autoComplete="off"
        />
        <JsonField
          label="Inputs schema"
          name="inputs_schema"
          hint={SCHEMA_HINT}
          rows={4}
          defaultValue={seed.inputs_schema}
          error={fieldErrors.inputs_schema ?? fieldError(error, "inputs_schema")}
        />
        <JsonField
          label="Outputs schema"
          name="outputs_schema"
          hint={SCHEMA_HINT}
          rows={4}
          defaultValue={seed.outputs_schema}
          error={fieldErrors.outputs_schema ?? fieldError(error, "outputs_schema")}
        />
        <JsonField
          label="Metadata"
          name="metadata"
          hint="A JSON object."
          rows={3}
          defaultValue={seed.metadata}
          error={fieldErrors.metadata ?? fieldError(error, "metadata")}
        />
        <FormFailure error={taken === null ? error : null} fields={["name", ...JSON_FIELDS]} />
        <div className="flex flex-wrap justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button strong type="submit" aria-disabled={update.isPending}>
            {update.isPending ? "Saving ..." : canRetry ? "Try again" : "Save"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

function DeleteDatasetDialog({
  workspaceId,
  dataset,
  onClose,
}: {
  workspaceId: string;
  dataset: Dataset;
  onClose: () => void;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/datasets/{dataset_id}", {
        path: { dataset_id: dataset.id },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: [workspaceId, "datasets"] });
      void navigate({ to: "/w/$workspaceId/datasets", params: { workspaceId } });
    },
  });
  return (
    <ConfirmDialog
      title="Delete dataset"
      confirmLabel="Delete dataset"
      busyLabel="Deleting ..."
      busy={remove.isPending}
      error={remove.error}
      onConfirm={() => remove.mutate()}
      onClose={onClose}
    >
      <p>
        Delete <span className="font-medium">{dataset.name}</span>? Its name becomes free.
        Experiments keep their link to it.
      </p>
    </ConfirmDialog>
  );
}

/** What a dataset is: description, stored schemas, and edits that do not make a version. */
export function DetailsPanel({
  workspaceId,
  exact,
  now,
}: {
  workspaceId: string;
  exact: ExactJson<Dataset>;
  now: number;
}) {
  const [dialog, setDialog] = useState<"edit" | "delete" | null>(null);
  const dataset = exact.value;
  const metadata = exactMember(exact, "metadata");
  const inputsSchema = exactMember(exact, "inputs_schema");
  const outputsSchema = exactMember(exact, "outputs_schema");

  return (
    <section aria-label="Details" className="flex flex-col gap-3 px-5 pt-3">
      <dl className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3">
        <Fact label="Description">{dataset.description ?? MISSING}</Fact>
        <Fact label="Data type">
          <MonoValue>{dataset.data_type}</MonoValue>
        </Fact>
        <Fact label="Created">
          <TimeAgo value={dataset.created_at} now={now} />
        </Fact>
        <Fact label="Modified">
          <TimeAgo value={dataset.modified_at} now={now} />
        </Fact>
      </dl>
      {inputsSchema !== null ? (
        <JsonBlock label="Inputs schema (stored, not enforced)" text={inputsSchema} />
      ) : null}
      {outputsSchema !== null ? (
        <JsonBlock label="Outputs schema (stored, not enforced)" text={outputsSchema} />
      ) : null}
      {metadata !== null && metadata !== "{}" ? (
        <JsonBlock label="Metadata" text={metadata} />
      ) : null}
      <div className="flex flex-wrap gap-2">
        <Button onClick={() => setDialog("edit")} className="-ml-2.5">
          Edit dataset
        </Button>
        <Button onClick={() => setDialog("delete")}>Delete dataset</Button>
      </div>
      {dialog === "edit" ? (
        <EditDatasetDialog
          workspaceId={workspaceId}
          exact={exact}
          onClose={() => setDialog(null)}
        />
      ) : null}
      {dialog === "delete" ? (
        <DeleteDatasetDialog
          workspaceId={workspaceId}
          dataset={dataset}
          onClose={() => setDialog(null)}
        />
      ) : null}
    </section>
  );
}
