import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type FormEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import { exactJson } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FIELD_CONTROL, FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { JsonField } from "../../design/json-field.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { useDebounced } from "../../design/use-debounced.ts";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { formText, jsonErrors } from "./json-input.ts";
import { type Dataset, useDatasetList } from "./queries.ts";

const GRID = "minmax(160px, 2fr) minmax(120px, 2fr) 80px 70px 100px";
const MIN_WIDTH = 590;
const SEARCH_DELAY_MS = 300;
const JSON_FIELDS = ["inputs_schema", "outputs_schema", "metadata"] as const;

const FROM = "/w/$workspaceId/datasets";

type DatasetCreate = components["schemas"]["DatasetCreate"];
type DataType = components["schemas"]["DataType"];

function columnsFor(workspaceId: string, now: number): DataColumn<Dataset>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/datasets/$datasetId"
          params={{ workspaceId, datasetId: row.id }}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "description",
      header: "Description",
      cell: (row) => <span className="text-muted">{row.description ?? MISSING}</span>,
    },
    {
      id: "examples",
      header: "Examples",
      align: "right",
      cell: (row) => <MonoValue>{row.example_count.toLocaleString("en-US")}</MonoValue>,
    },
    {
      id: "version",
      header: "Version",
      align: "right",
      cell: (row) => <MonoValue>{row.latest_version.toLocaleString("en-US")}</MonoValue>,
    },
    {
      id: "modified",
      header: "Modified",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.modified_at} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: Dataset) => row.id;

function SearchBox({
  value,
  onSearch,
}: {
  value: string | undefined;
  onSearch: (text: string | undefined) => void;
}) {
  const [text, setText] = useState(value ?? "");
  const settled = useDebounced(text.trim(), SEARCH_DELAY_MS);
  const sent = useRef(value ?? "");

  useEffect(() => {
    if (settled !== sent.current) {
      sent.current = settled;
      onSearch(settled || undefined);
    }
  }, [settled, onSearch]);

  // The URL can change from elsewhere: Clear filters, or the back button.
  useEffect(() => {
    if ((value ?? "") !== sent.current) {
      sent.current = value ?? "";
      setText(value ?? "");
    }
  }, [value]);

  return (
    <label className="ml-auto flex min-w-45 flex-[0_1_280px] items-center">
      <span className="sr-only">Search datasets</span>
      <input
        type="search"
        placeholder="Search datasets"
        value={text}
        onChange={(event) => setText(event.target.value)}
        className={FIELD_CONTROL}
      />
    </label>
  );
}

const SCHEMA_HINT = "Optional. Stored and shown, not enforced.";

function CreateDatasetDialog({
  workspaceId,
  onClose,
}: {
  workspaceId: string;
  onClose: () => void;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});

  const create = useMutation({
    mutationFn: (body: DatasetCreate) => inWorkspace(workspaceId).post("/datasets", { body }),
    onSuccess: (dataset) => {
      void queryClient.invalidateQueries({ queryKey: [workspaceId, "datasets"] });
      void navigate({
        to: "/w/$workspaceId/datasets/$datasetId",
        params: { workspaceId, datasetId: dataset.id },
      });
    },
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (create.isPending) {
      return;
    }
    const form = new FormData(event.currentTarget);
    const errors = jsonErrors(form, JSON_FIELDS);
    setFieldErrors(errors);
    if (Object.keys(errors).length > 0) {
      return;
    }
    const description = formText(form, "description");
    const exact = (name: (typeof JSON_FIELDS)[number]) => {
      const text = formText(form, name);
      return text === "" ? undefined : exactJson<DatasetCreate["metadata"]>(text);
    };
    create.mutate({
      name: formText(form, "name"),
      data_type: formText(form, "data_type") as DataType,
      description: description === "" ? undefined : description,
      inputs_schema: exact("inputs_schema"),
      outputs_schema: exact("outputs_schema"),
      metadata: exact("metadata"),
    });
  };

  const error = create.error;
  const taken = error instanceof ApiError && error.status === 409 ? error.message : null;
  const canRetry = error !== null && describeError(error).canRetry;

  return (
    <Dialog title="Create dataset" onClose={onClose}>
      <form
        aria-label="Create dataset"
        onSubmit={submit}
        className="flex flex-col gap-3"
        noValidate
      >
        <TextField
          label="Name"
          name="name"
          required
          maxLength={500}
          autoComplete="off"
          error={taken ?? fieldError(error, "name")}
        />
        <TextField label="Description" name="description" autoComplete="off" />
        <label className="flex flex-col gap-1 text-label text-muted">
          Data type
          <select name="data_type" defaultValue="kv" className={FIELD_CONTROL}>
            <option value="kv">kv</option>
            <option value="llm">llm</option>
            <option value="chat">chat</option>
          </select>
        </label>
        <JsonField
          label="Inputs schema"
          name="inputs_schema"
          hint={SCHEMA_HINT}
          rows={3}
          error={fieldErrors.inputs_schema ?? fieldError(error, "inputs_schema")}
        />
        <JsonField
          label="Outputs schema"
          name="outputs_schema"
          hint={SCHEMA_HINT}
          rows={3}
          error={fieldErrors.outputs_schema ?? fieldError(error, "outputs_schema")}
        />
        <JsonField
          label="Metadata"
          name="metadata"
          hint="Optional. A JSON object."
          rows={2}
          error={fieldErrors.metadata ?? fieldError(error, "metadata")}
        />
        <FormFailure
          error={taken === null ? error : null}
          fields={["name", "inputs_schema", "outputs_schema", "metadata"]}
        />
        <div className="flex flex-wrap justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button strong type="submit" aria-disabled={create.isPending}>
            {create.isPending ? "Creating ..." : canRetry ? "Try again" : "Create dataset"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

export function DatasetsPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const [creating, setCreating] = useState(false);
  const createButton = useRef<HTMLButtonElement>(null);
  const { datasets, rows } = useDatasetList(workspaceId, search.q);
  const [now] = useState(() => Date.now());
  const columns = useMemo(() => columnsFor(workspaceId, now), [workspaceId, now]);

  const onSearch = useCallback(
    (text: string | undefined) => void navigate({ search: { q: text }, replace: true }),
    [navigate],
  );

  const hasRows = rows.length > 0;
  const create = (
    <Button strong onClick={() => setCreating(true)} className="-ml-2.5">
      Create dataset
    </Button>
  );

  return (
    <>
      <PageHeader title="Datasets">
        <SearchBox value={search.q} onSearch={onSearch} />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <output>
          {datasets.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {datasets.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Button ref={createButton} strong onClick={() => setCreating(true)}>
          Create dataset
        </Button>
      </div>
      {datasets.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={datasets.error}
            onRetry={() =>
              datasets.isFetchNextPageError ? datasets.fetchNextPage() : datasets.refetch()
            }
          />
        </div>
      ) : null}
      {hasRows ? (
        <DataTable
          label="Datasets"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={datasets.hasNextPage}
          loadingMore={datasets.isFetchingNextPage}
          onLoadMore={datasets.isFetchNextPageError ? undefined : datasets.fetchNextPage}
          listKey={search.q ?? ""}
        />
      ) : datasets.isPending || datasets.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : datasets.isError ? (
        <StateView kind="error" error={datasets.error} onRetry={() => datasets.refetch()} />
      ) : search.q !== undefined ? (
        <StateView kind="empty" title="No dataset has that name">
          <Button
            strong
            onClick={() => {
              onSearch(undefined);
              createButton.current?.focus();
            }}
            className="-ml-2.5"
          >
            Clear filters
          </Button>
        </StateView>
      ) : (
        <StateView kind="empty" title="No datasets yet">
          <p>A dataset keeps versioned examples to test against.</p>
          {create}
        </StateView>
      )}
      {creating ? (
        <CreateDatasetDialog workspaceId={workspaceId} onClose={() => setCreating(false)} />
      ) : null}
    </>
  );
}
