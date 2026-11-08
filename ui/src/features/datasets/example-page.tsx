import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type FormEvent, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import { exactJson, prettyJson } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { ConfirmDialog, Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { JsonBlock } from "../../design/json-block.tsx";
import { JsonField } from "../../design/json-field.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "./fact.tsx";
import { formText, jsonErrors, seedText } from "./json-input.ts";
import { LiveNote } from "./live-note.tsx";
import { type ExampleView, afterDatasetWrite, useExample } from "./queries.ts";
import { type VersionPin, isPinned, parseDatasetSearch, pinOf } from "./search.ts";

const FROM = "/w/$workspaceId/datasets/$datasetId/examples/$exampleId";

type ExampleUpdate = components["schemas"]["ExampleUpdate"];
type Attachment = components["schemas"]["Attachment"];

const JSON_FIELDS = ["inputs", "outputs", "metadata"] as const;
const WRITE_NOTE =
  "Saving makes a new version of this dataset. Earlier versions keep this example.";

function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  const kib = bytes / 1024;
  return kib < 1024 ? `${kib.toFixed(1)} KiB` : `${(kib / 1024).toFixed(1)} MiB`;
}

function SourceRun({ workspaceId, runId }: { workspaceId: string; runId: string }) {
  const run = useQuery({
    queryKey: workspaceKey(workspaceId, "run", runId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/runs/{run_id}", { path: { run_id: runId }, signal }),
  });
  if (run.data) {
    return (
      <Link
        to="/w/$workspaceId/traces/$traceId"
        params={{ workspaceId, traceId: run.data.trace_id }}
        search={{ step: runId }}
        className={STANDALONE_LINK}
      >
        <MonoValue>{runId}</MonoValue>
      </Link>
    );
  }
  return (
    <span>
      <MonoValue>{runId}</MonoValue>
      {run.isError ? <span className="text-muted"> (the run cannot be read)</span> : null}
    </span>
  );
}

function AttachmentRow({
  workspaceId,
  datasetId,
  exampleId,
  pin,
  attachment,
}: {
  workspaceId: string;
  datasetId: string;
  exampleId: string;
  pin: VersionPin;
  attachment: Attachment;
}) {
  const download = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).getBlob(
        "/datasets/{dataset_id}/examples/{example_id}/attachments/{name}",
        {
          path: { dataset_id: datasetId, example_id: exampleId, name: attachment.name },
          query: { ...pin },
        },
      ),
    onSuccess: (blob) => {
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = attachment.name;
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 0);
    },
  });
  return (
    <li className="flex flex-wrap items-center gap-x-3">
      <span className="wrap-anywhere">{attachment.name}</span>
      <span className="text-muted">
        <MonoValue>{attachment.content_type}</MonoValue>
      </span>
      <MonoValue>{formatBytes(attachment.size_bytes)}</MonoValue>
      <Button
        aria-disabled={download.isPending}
        aria-label={`Download ${attachment.name}`}
        onClick={() => !download.isPending && download.mutate()}
      >
        {download.isPending ? "Downloading ..." : "Download"}
      </Button>
      {download.error ? <FormFailure error={download.error} /> : null}
    </li>
  );
}

function EditExampleDialog({
  workspaceId,
  datasetId,
  exampleId,
  view,
  onClose,
  onSaved,
}: {
  workspaceId: string;
  datasetId: string;
  exampleId: string;
  view: ExampleView;
  onClose: () => void;
  onSaved: (version: number) => void;
}) {
  const queryClient = useQueryClient();
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const seed = {
    // Required, so an empty object shows as one: an empty field is a mistake here.
    inputs: prettyJson(view.inputs),
    outputs: seedText(view.outputs),
    metadata: seedText(view.metadata),
  };
  const seedSplits = view.example.splits.join(", ");

  const update = useMutation({
    mutationFn: (body: ExampleUpdate) =>
      inWorkspace(workspaceId).patch("/datasets/{dataset_id}/examples/{example_id}", {
        path: { dataset_id: datasetId, example_id: exampleId },
        body,
        contentType: "application/merge-patch+json",
      }),
    onSuccess: (example) => {
      afterDatasetWrite(queryClient, workspaceId, datasetId);
      onSaved(example.version);
    },
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (update.isPending) {
      return;
    }
    const form = new FormData(event.currentTarget);
    const errors = jsonErrors(form, JSON_FIELDS);
    if (formText(form, "inputs") === "") {
      errors.inputs = "Inputs are required: a JSON object.";
    }
    setFieldErrors(errors);
    if (Object.keys(errors).length > 0) {
      return;
    }
    const body: ExampleUpdate = {};
    const inputs = formText(form, "inputs");
    if (inputs !== seed.inputs) {
      body.inputs = exactJson<ExampleUpdate["inputs"]>(inputs);
    }
    const outputs = formText(form, "outputs");
    if (outputs !== seed.outputs) {
      body.outputs =
        outputs === "" ? null : exactJson<NonNullable<ExampleUpdate["outputs"]>>(outputs);
    }
    const metadata = formText(form, "metadata");
    if (metadata !== seed.metadata) {
      body.metadata = exactJson<ExampleUpdate["metadata"]>(metadata === "" ? "{}" : metadata);
    }
    const splits = formText(form, "splits");
    if (splits !== seedSplits) {
      const names = splits
        .split(",")
        .map((name) => name.trim())
        .filter(Boolean);
      if (names.length === 0) {
        setFieldErrors({ ...errors, splits: "Name at least one split." });
        return;
      }
      body.splits = names;
    }
    if (Object.keys(body).length === 0) {
      onClose();
      return;
    }
    update.mutate(body);
  };

  const error = update.error;
  const canRetry = error !== null && describeError(error).canRetry;

  return (
    <Dialog title="Edit example" onClose={onClose}>
      <form aria-label="Edit example" onSubmit={submit} className="flex flex-col gap-3" noValidate>
        <p className="text-muted">{WRITE_NOTE}</p>
        <JsonField
          label="Inputs"
          name="inputs"
          rows={8}
          defaultValue={seed.inputs}
          error={fieldErrors.inputs ?? fieldError(error, "inputs")}
        />
        <JsonField
          label="Outputs"
          name="outputs"
          rows={8}
          defaultValue={seed.outputs}
          hint="Leave empty to clear them."
          error={fieldErrors.outputs ?? fieldError(error, "outputs")}
        />
        <JsonField
          label="Metadata"
          name="metadata"
          rows={3}
          defaultValue={seed.metadata}
          error={fieldErrors.metadata ?? fieldError(error, "metadata")}
        />
        <TextField
          label="Splits, comma separated"
          name="splits"
          defaultValue={seedSplits}
          autoComplete="off"
          error={fieldErrors.splits ?? fieldError(error, "splits")}
        />
        <FormFailure error={error} fields={["inputs", "outputs", "metadata", "splits"]} />
        <div className="flex flex-wrap justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button strong type="submit" aria-disabled={update.isPending}>
            {update.isPending ? "Saving ..." : canRetry ? "Try again" : "Save as new version"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

function DeleteExampleDialog({
  workspaceId,
  datasetId,
  exampleId,
  onClose,
  onDeleted,
}: {
  workspaceId: string;
  datasetId: string;
  exampleId: string;
  onClose: () => void;
  onDeleted: () => void;
}) {
  const queryClient = useQueryClient();
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/datasets/{dataset_id}/examples/{example_id}", {
        path: { dataset_id: datasetId, example_id: exampleId },
      }),
    onSuccess: () => {
      afterDatasetWrite(queryClient, workspaceId, datasetId);
      onDeleted();
    },
  });
  return (
    <ConfirmDialog
      title="Delete example"
      confirmLabel="Delete example"
      busyLabel="Deleting ..."
      busy={remove.isPending}
      error={remove.error}
      onConfirm={() => remove.mutate()}
      onClose={onClose}
    >
      <p>This makes a new version without this example. Earlier versions still contain it.</p>
    </ConfirmDialog>
  );
}

export function ExamplePage() {
  const { workspaceId, datasetId, exampleId } = useParams({ from: FROM });
  // Read again: the router leaves in place what its validator dropped.
  const search = parseDatasetSearch(useSearch({ from: FROM }));
  const pin = pinOf(search);
  const split = search.split;
  const navigate = useNavigate();
  const view = useExample(workspaceId, datasetId, exampleId, pin);
  const [now] = useState(() => Date.now());
  const [dialog, setDialog] = useState<"edit" | "delete" | null>(null);
  const [saved, setSaved] = useState<number | null>(null);
  const backLinkElement = useRef<HTMLAnchorElement>(null);
  const pinned = isPinned(pin);
  const title = `Example ${exampleId.slice(0, 8)}`;

  const backLink = (
    <Link
      ref={backLinkElement}
      to="/w/$workspaceId/datasets/$datasetId"
      params={{ workspaceId, datasetId }}
      search={{ ...pin, split }}
      className={`${STANDALONE_LINK} ml-auto`}
    >
      Back to the dataset
    </Link>
  );

  const latestLink = (
    <Link
      to="/w/$workspaceId/datasets/$datasetId/examples/$exampleId"
      params={{ workspaceId, datasetId, exampleId }}
      search={{ split }}
      // The link goes away with the pin, and only a search param changes.
      onClick={() => backLinkElement.current?.focus()}
      className={STANDALONE_LINK}
    >
      Read the latest version
    </Link>
  );

  if (view.isPending) {
    return (
      <>
        <PageHeader title={title}>{backLink}</PageHeader>
        <StateView kind="loading" />
      </>
    );
  }
  if (view.isError && view.data === undefined) {
    const notFoundAtPin = pinned && view.error instanceof ApiError && view.error.status === 404;
    return (
      <>
        <PageHeader title={title}>{backLink}</PageHeader>
        <StateView kind="error" error={view.error} onRetry={() => view.refetch()} />
        {notFoundAtPin ? <div className="px-5">{latestLink}</div> : null}
      </>
    );
  }

  const { example, inputs, outputs, metadata } = view.data;

  return (
    <>
      <PageHeader title={title}>{backLink}</PageHeader>
      {pinned ? (
        <div className="flex flex-wrap items-center gap-x-2 px-5 pt-3">
          <output>Read at a pinned version, so read-only.</output>
          {latestLink}
        </div>
      ) : null}
      <LiveNote className="px-5 pt-3">
        {saved !== null ? `Saved as version ${saved}.` : null}
      </LiveNote>
      <LiveNote className="pt-3">
        {view.isError ? <StaleNote error={view.error} onRetry={() => view.refetch()} /> : null}
      </LiveNote>
      <div className="flex min-w-0 flex-col gap-3 p-5">
        <dl className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3">
          <Fact label="Revision from version">
            <MonoValue>{example.version.toLocaleString("en-US")}</MonoValue>
          </Fact>
          <Fact label="Splits">{example.splits.join(", ")}</Fact>
          <Fact label="Created">
            <TimeAgo value={example.created_at} now={now} />
          </Fact>
          <Fact label="Modified">
            <TimeAgo value={example.modified_at} now={now} />
          </Fact>
          {example.source_run_id ? (
            <Fact label="From run">
              <SourceRun workspaceId={workspaceId} runId={example.source_run_id} />
            </Fact>
          ) : null}
        </dl>
        <JsonBlock label="Inputs" text={inputs} />
        {outputs !== null ? <JsonBlock label="Outputs" text={outputs} /> : null}
        {metadata !== null && metadata !== "{}" ? (
          <JsonBlock label="Metadata" text={metadata} />
        ) : null}
        {(example.attachments?.length ?? 0) > 0 ? (
          <section aria-label="Attachments" className="flex flex-col gap-1">
            <h2 className="text-label font-medium text-muted">Attachments</h2>
            <ul className="flex flex-col">
              {example.attachments?.map((attachment) => (
                <AttachmentRow
                  key={attachment.name}
                  workspaceId={workspaceId}
                  datasetId={datasetId}
                  exampleId={exampleId}
                  pin={pin}
                  attachment={attachment}
                />
              ))}
            </ul>
          </section>
        ) : null}
        {pinned ? null : (
          <div className="flex flex-wrap gap-2">
            <Button strong onClick={() => setDialog("edit")} className="-ml-2.5">
              Edit example
            </Button>
            <Button onClick={() => setDialog("delete")}>Delete example</Button>
          </div>
        )}
      </div>
      {dialog === "edit" ? (
        <EditExampleDialog
          workspaceId={workspaceId}
          datasetId={datasetId}
          exampleId={exampleId}
          view={view.data}
          onClose={() => setDialog(null)}
          onSaved={(version) => {
            setDialog(null);
            setSaved(version);
          }}
        />
      ) : null}
      {dialog === "delete" ? (
        <DeleteExampleDialog
          workspaceId={workspaceId}
          datasetId={datasetId}
          exampleId={exampleId}
          onClose={() => setDialog(null)}
          onDeleted={() =>
            void navigate({
              to: "/w/$workspaceId/datasets/$datasetId",
              params: { workspaceId, datasetId },
              search: { split },
            })
          }
        />
      ) : null}
    </>
  );
}
