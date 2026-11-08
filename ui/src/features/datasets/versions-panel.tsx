import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, type RefObject, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { describeError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { type DatasetVersion, afterTagWrite, useVersions } from "./queries.ts";
import type { DatasetSearch } from "./search.ts";

const GRID = "100px 110px minmax(160px, 1fr)";
const MIN_WIDTH = 400;
const RESERVED_TAG = "latest";

type VersionsPanelProps = {
  workspaceId: string;
  datasetId: string;
  search: DatasetSearch;
  /** The version the page reads, which the Version of the tag form follows. */
  reading: number | undefined;
  latestVersion: number;
  now: number;
  onReadAsOf: (asOf: string) => void;
};

/** Lines a button up with the fields beside it, whichever of them shows an error below. */
function UnderLabel({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <span aria-hidden="true" className="invisible text-label">
        Label
      </span>
      {children}
    </div>
  );
}

function TagForm({
  workspaceId,
  datasetId,
  version,
  tagInput,
}: {
  workspaceId: string;
  datasetId: string;
  version: number;
  tagInput: RefObject<HTMLInputElement | null>;
}) {
  const queryClient = useQueryClient();
  const [refused, setRefused] = useState<string | null>(null);

  const putTag = useMutation({
    mutationFn: (input: { tag: string; version: number }) =>
      inWorkspace(workspaceId).put("/datasets/{dataset_id}/tags/{tag}", {
        path: { dataset_id: datasetId, tag: input.tag },
        body: { version: input.version },
      }),
    onSuccess: () => afterTagWrite(queryClient, workspaceId, datasetId),
  });

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (putTag.isPending) {
      return;
    }
    const element = event.currentTarget;
    const form = new FormData(element);
    const tag = String(form.get("tag")).trim();
    if (tag === "") {
      setRefused("Give the tag a name.");
      return;
    }
    if (tag === RESERVED_TAG) {
      setRefused("The tag latest is reserved: it always follows the newest version.");
      return;
    }
    setRefused(null);
    putTag.mutate(
      { tag, version: Number(form.get("version")) },
      {
        onSuccess: () => {
          const input = element.elements.namedItem("tag");
          if (input instanceof HTMLInputElement) {
            input.value = "";
          }
        },
      },
    );
  };

  const error = putTag.error;
  const canRetry = error !== null && describeError(error).canRetry;

  return (
    <form
      aria-label="Add tag"
      onSubmit={submit}
      className="flex flex-col gap-2 rounded-md bg-panel p-3"
    >
      <div className="flex flex-wrap items-start gap-2">
        <TextField
          label="Tag"
          name="tag"
          ref={tagInput}
          required
          autoComplete="off"
          error={refused ?? fieldError(error, "tag")}
          className="flex-[1_1_160px]"
        />
        <TextField
          key={version}
          label="Version"
          name="version"
          type="number"
          min={1}
          required
          mono
          defaultValue={version > 0 ? version : undefined}
          error={fieldError(error, "version")}
          className="w-28"
        />
        <UnderLabel>
          <Button strong type="submit" aria-disabled={putTag.isPending}>
            {putTag.isPending ? "Adding ..." : canRetry ? "Try again" : "Add tag"}
          </Button>
        </UnderLabel>
      </div>
      <p className="text-label text-muted">
        A tag names one version. Adding a tag that exists moves it to this version.
      </p>
      <FormFailure error={error} fields={["tag", "version"]} />
    </form>
  );
}

/** Reading a tag and removing it. Its own list: rows have one height, and tags do not fit one. */
function TagList({
  workspaceId,
  datasetId,
  split,
  rows,
  busy,
  onRemove,
}: {
  workspaceId: string;
  datasetId: string;
  split: string[] | undefined;
  rows: DatasetVersion[];
  busy: boolean;
  onRemove: (tag: string) => void;
}) {
  const tagged = rows.flatMap((row) => row.tags.map((tag) => ({ tag, version: row.version })));
  if (tagged.length === 0) {
    return null;
  }
  return (
    <ul aria-label="Tags" className="flex max-h-44 flex-wrap gap-x-4 overflow-y-auto">
      {tagged.map(({ tag, version }) => (
        <li key={tag} className="flex max-w-full min-w-0 items-center gap-x-1.5">
          <Link
            to="/w/$workspaceId/datasets/$datasetId"
            params={{ workspaceId, datasetId }}
            search={{ tag, split }}
            className={`${STANDALONE_LINK} min-w-0 font-mono text-label wrap-anywhere`}
          >
            {tag}
          </Link>
          <span className="shrink-0 text-muted">
            version <MonoValue>{version.toLocaleString("en-US")}</MonoValue>
          </span>
          <Button
            aria-label={`Remove tag ${tag}`}
            aria-disabled={busy}
            onClick={() => (busy ? undefined : onRemove(tag))}
            className="shrink-0 px-1.5"
          >
            Remove
          </Button>
        </li>
      ))}
    </ul>
  );
}

/** The value a `datetime-local` input shows for a time, in local time. */
function toLocalInput(value: string): string {
  const time = new Date(value);
  const local = new Date(time.getTime() - time.getTimezoneOffset() * 60_000);
  return local.toISOString().slice(0, 19);
}

function ReadAsOfForm({
  value,
  onRead,
}: {
  value: string | undefined;
  onRead: (asOf: string) => void;
}) {
  const [refused, setRefused] = useState(false);
  return (
    <form
      aria-label="Time to read at"
      onSubmit={(event) => {
        event.preventDefault();
        const form = new FormData(event.currentTarget);
        const time = new Date(String(form.get("as_of")));
        const valid = !Number.isNaN(time.getTime());
        setRefused(!valid);
        if (valid) {
          onRead(time.toISOString());
        }
      }}
      className="flex flex-wrap items-start gap-2"
    >
      <TextField
        label="Read as of a time"
        name="as_of"
        type="datetime-local"
        step={1}
        required
        defaultValue={value === undefined ? undefined : toLocalInput(value)}
        error={refused ? "Give a date and a time." : null}
      />
      <UnderLabel>
        <Button strong type="submit">
          Read as of
        </Button>
      </UnderLabel>
    </form>
  );
}

function columnsFor({
  workspaceId,
  datasetId,
  search,
  now,
}: VersionsPanelProps): DataColumn<DatasetVersion>[] {
  return [
    {
      id: "version",
      header: "Version",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/datasets/$datasetId"
          params={{ workspaceId, datasetId }}
          search={{ version: row.version, split: search.split }}
          className={ROW_LINK}
        >
          Version {row.version.toLocaleString("en-US")}
        </Link>
      ),
    },
    {
      id: "created",
      header: "Made",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.as_of} now={now} />
        </span>
      ),
    },
    {
      id: "tags",
      header: "Tags",
      cell: (row) =>
        row.tags.length > 0 ? (
          <span title={row.tags.join(", ")}>
            <MonoValue>{row.tags.join(", ")}</MonoValue>
          </span>
        ) : (
          <span className="text-muted">{MISSING}</span>
        ),
    },
  ];
}

const getRowId = (row: DatasetVersion) => String(row.version);

/** Versions, oldest reading included, and the tags that name them. docs/ui.md section 7.9. */
export function VersionsPanel(props: VersionsPanelProps) {
  const { workspaceId, datasetId, reading, latestVersion, search, now, onReadAsOf } = props;
  const { versions, rows } = useVersions(workspaceId, datasetId);
  const tagInput = useRef<HTMLInputElement>(null);
  const queryClient = useQueryClient();
  const remove = useMutation({
    mutationFn: (tag: string) =>
      inWorkspace(workspaceId).delete("/datasets/{dataset_id}/tags/{tag}", {
        path: { dataset_id: datasetId, tag },
      }),
    onSuccess: () => {
      afterTagWrite(queryClient, workspaceId, datasetId);
      // The button that was pressed goes away with its tag.
      tagInput.current?.focus();
    },
  });
  const columns = useMemo(
    () => columnsFor({ workspaceId, datasetId, search, reading, latestVersion, now, onReadAsOf }),
    [workspaceId, datasetId, search, reading, latestVersion, now, onReadAsOf],
  );

  return (
    <section aria-label="Versions" className="flex flex-col gap-3 px-5 pt-3">
      {latestVersion > 0 ? (
        <TagForm
          workspaceId={workspaceId}
          datasetId={datasetId}
          version={reading ?? latestVersion}
          tagInput={tagInput}
        />
      ) : null}
      {latestVersion > 0 ? <ReadAsOfForm value={search.as_of} onRead={onReadAsOf} /> : null}
      <TagList
        workspaceId={workspaceId}
        datasetId={datasetId}
        split={search.split}
        rows={rows}
        busy={remove.isPending}
        onRemove={remove.mutate}
      />
      <FormFailure error={remove.error} />
      {versions.isError && rows.length > 0 ? (
        <StaleNote error={versions.error} onRetry={() => versions.refetch()} />
      ) : null}
      {rows.length > 0 ? (
        <div className="-mx-2 flex h-72 flex-col">
          <DataTable
            label="Versions"
            columns={columns}
            data={rows}
            getRowId={getRowId}
            template={GRID}
            minWidth={MIN_WIDTH}
            selectedRowId={reading === undefined ? undefined : String(reading)}
            hasMore={versions.hasNextPage}
            loadingMore={versions.isFetchingNextPage}
            onLoadMore={versions.isFetchNextPageError ? undefined : versions.fetchNextPage}
            listKey={datasetId}
          />
        </div>
      ) : versions.isPending ? (
        <StateView kind="loading" />
      ) : versions.isError ? (
        <StateView kind="error" error={versions.error} onRetry={() => versions.refetch()} />
      ) : (
        <StateView kind="empty" title="No versions yet">
          Every write of examples makes a version.
        </StateView>
      )}
    </section>
  );
}
