import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type ReactNode, type Ref, useMemo, useRef, useState } from "react";

import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { type AddResult, AddExamplesDialog } from "./add-examples-dialog.tsx";
import { DetailsPanel } from "./details-panel.tsx";
import { LiveNote } from "./live-note.tsx";
import { ExperimentsPanel } from "./experiments-panel.tsx";
import { type ExampleView, useDataset, useExamples } from "./queries.ts";
import {
  type DatasetSearch,
  type VersionPin,
  isPinned,
  parseDatasetSearch,
  pinOf,
} from "./search.ts";
import { VersionsPanel } from "./versions-panel.tsx";

const GRID = "minmax(220px, 2fr) minmax(180px, 2fr) 120px 96px";
const MIN_WIDTH = 660;
const PREVIEW_CHARS = 200;

const FROM = "/w/$workspaceId/datasets/$datasetId";

type Panel = "details" | "versions" | "experiments";

/** Payloads are cut here, and open whole in the example. docs/ui.md section 7.9. */
const cut = (text: string): string =>
  text.length > PREVIEW_CHARS ? `${text.slice(0, PREVIEW_CHARS)} ...` : text;

function columnsFor(
  workspaceId: string,
  datasetId: string,
  rowSearch: DatasetSearch,
  now: number,
): DataColumn<ExampleView>[] {
  return [
    {
      id: "inputs",
      header: "Inputs",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/datasets/$datasetId/examples/$exampleId"
          params={{ workspaceId, datasetId, exampleId: row.example.id }}
          search={rowSearch}
          className={`${ROW_LINK} font-mono text-label font-normal`}
        >
          {cut(row.inputs)}
        </Link>
      ),
    },
    {
      id: "outputs",
      header: "Outputs",
      cell: (row) =>
        row.outputs === null ? (
          <span className="text-muted">{MISSING}</span>
        ) : (
          <MonoValue>{cut(row.outputs)}</MonoValue>
        ),
    },
    {
      id: "splits",
      header: "Splits",
      cell: (row) => <span className="text-muted">{row.example.splits.join(", ")}</span>,
    },
    {
      id: "created",
      header: "Created",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.example.created_at} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: ExampleView) => row.example.id;

function ReadingNote({
  pin,
  version,
  older,
  latestLink,
}: {
  pin: VersionPin;
  version: number | undefined;
  older: boolean;
  latestLink: ReactNode;
}) {
  const named =
    pin.tag !== undefined ? (
      <>
        {" "}
        (tag <MonoValue>{pin.tag}</MonoValue>)
      </>
    ) : pin.as_of !== undefined ? (
      <>
        {" "}
        (as of <MonoValue>{pin.as_of}</MonoValue>)
      </>
    ) : null;
  return (
    <div className="flex flex-wrap items-center gap-x-2 px-5 pt-3">
      {/* Always there: a live region only speaks when text changes inside it. */}
      <output className="min-w-0 wrap-anywhere">
        {version !== undefined ? (
          <>
            Reading version <MonoValue>{version.toLocaleString("en-US")}</MonoValue>
            {named}
            {older ? ", an older version, read-only." : isPinned(pin) ? "." : ", the latest."}
          </>
        ) : null}
      </output>
      {version !== undefined ? latestLink : null}
    </div>
  );
}

function SplitFilter({
  splits,
  chosen,
  onToggle,
}: {
  splits: string[];
  chosen: string[];
  onToggle: (split: string) => void;
}) {
  // Splits of the latest version. A split named in the URL stays, so it can be turned off.
  const shown = [...new Set([...splits, ...chosen])];
  if (shown.length === 0) {
    return null;
  }
  return (
    <fieldset aria-label="Split" className="flex min-w-0 flex-wrap items-center gap-x-1">
      <span className="text-muted">Split</span>
      {shown.map((split) => (
        <Button
          key={split}
          aria-pressed={chosen.includes(split)}
          onClick={() => onToggle(split)}
          className="wrap-anywhere aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
        >
          {split}
        </Button>
      ))}
    </fieldset>
  );
}

function PanelToggle({
  label,
  shown,
  onClick,
  ref,
}: {
  label: string;
  shown: boolean;
  onClick: () => void;
  ref?: Ref<HTMLButtonElement>;
}) {
  return (
    <Button ref={ref} aria-expanded={shown} onClick={onClick} className="aria-expanded:text-ink">
      {label}
    </Button>
  );
}

export function DatasetPage() {
  const { workspaceId, datasetId } = useParams({ from: FROM });
  // Read again: the router leaves in place what its validator dropped.
  const rawSearch = useSearch({ from: FROM });
  const search = useMemo(() => parseDatasetSearch(rawSearch), [rawSearch]);
  const navigate = useNavigate({ from: FROM });
  const dataset = useDataset(workspaceId, datasetId);
  const { examples, rows, version, drifted, listKey, refresh } = useExamples(
    workspaceId,
    datasetId,
    search,
  );
  const [panel, setPanel] = useState<Panel | null>(null);
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const versionsButton = useRef<HTMLButtonElement>(null);
  const tableElement = useRef<HTMLDivElement>(null);
  const [now] = useState(() => Date.now());

  const pin = useMemo(() => pinOf(search), [search]);
  const rowSearch = useMemo(() => ({ ...pin, split: search.split }), [pin, search.split]);
  const columns = useMemo(
    () => columnsFor(workspaceId, datasetId, rowSearch, now),
    [workspaceId, datasetId, rowSearch, now],
  );

  const toggle = (next: Panel) => setPanel((current) => (current === next ? null : next));

  const change = (next: (current: DatasetSearch) => DatasetSearch) =>
    void navigate({ search: next, replace: true });

  const toggleSplit = (split: string) => {
    change((current) => {
      const chosen = current.split ?? [];
      const nextSplits = chosen.includes(split)
        ? chosen.filter((name) => name !== split)
        : [...chosen, split];
      return { ...current, split: nextSplits.length > 0 ? nextSplits : undefined };
    });
    // A split named only in the URL goes away with its toggle.
    if (dataset.data !== undefined && !dataset.data.value.splits.includes(split)) {
      versionsButton.current?.focus();
    }
  };

  const latestSearch = search.split ? { split: search.split } : {};

  const onAdded = ({ examples: added, versions }: AddResult) => {
    setAdding(false);
    setNotice(
      `Added ${added.toLocaleString("en-US")} ${added === 1 ? "example" : "examples"} as version ${versions.at(-1)}.`,
    );
    if (isPinned(pin)) {
      void navigate({ search: latestSearch, replace: true });
    }
  };

  if (dataset.isError && !dataset.data) {
    return (
      <>
        <PageHeader title="Dataset" />
        <StateView kind="error" error={dataset.error} onRetry={() => dataset.refetch()} />
        <div className="px-5">
          <Link to="/w/$workspaceId/datasets" params={{ workspaceId }} className={STANDALONE_LINK}>
            All datasets
          </Link>
        </div>
      </>
    );
  }

  const info = dataset.data?.value;
  const pinned = isPinned(pin);
  const older =
    pinned && info !== undefined && version !== undefined && version < info.latest_version;
  const latestLink = pinned ? (
    <Link
      to="/w/$workspaceId/datasets/$datasetId"
      params={{ workspaceId, datasetId }}
      search={latestSearch}
      // The link goes away with the pin, and only a search param changes.
      onClick={() => versionsButton.current?.focus()}
      className={STANDALONE_LINK}
    >
      Read the latest{info ? ` (version ${info.latest_version.toLocaleString("en-US")})` : ""}
    </Link>
  ) : null;

  const unknownVersion =
    examples.isError &&
    !rows.length &&
    pinned &&
    examples.error instanceof ApiError &&
    examples.error.status === 404;

  const emptyDataset = info !== undefined && info.latest_version === 0;
  const filtered = search.split !== undefined;
  const beforeFirstVersion = pinned && version === 0;

  const hasRows = rows.length > 0;
  // A pinned read says only once it is back whether it is an older version.
  const canWrite = info !== undefined && (!pinned || version !== undefined) && !older;

  return (
    <>
      <PageHeader title={info?.name ?? "Dataset"}>
        <Link
          to="/w/$workspaceId/datasets"
          params={{ workspaceId }}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All datasets
        </Link>
      </PageHeader>

      <ReadingNote pin={pin} version={version} older={older} latestLink={latestLink} />

      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-1 text-muted">
        <output>
          {examples.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {examples.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        {canWrite ? (
          <Button ref={addButton} strong onClick={() => setAdding(true)}>
            Add examples
          </Button>
        ) : null}
        <PanelToggle
          ref={versionsButton}
          label="Versions"
          shown={panel === "versions"}
          onClick={() => toggle("versions")}
        />
        <PanelToggle
          label="Experiments"
          shown={panel === "experiments"}
          onClick={() => toggle("experiments")}
        />
        <PanelToggle
          label="Details"
          shown={panel === "details"}
          onClick={() => toggle("details")}
        />
        {info ? (
          <SplitFilter splits={info.splits} chosen={search.split ?? []} onToggle={toggleSplit} />
        ) : null}
        <LiveNote className="text-ink">{notice}</LiveNote>
      </div>

      {panel === "versions" && info ? (
        <VersionsPanel
          workspaceId={workspaceId}
          datasetId={datasetId}
          search={search}
          reading={version}
          latestVersion={info.latest_version}
          now={now}
          onReadAsOf={(asOf) => change((current) => ({ as_of: asOf, split: current.split }))}
        />
      ) : null}
      {panel === "experiments" ? (
        <ExperimentsPanel workspaceId={workspaceId} datasetId={datasetId} now={now} />
      ) : null}
      {panel === "details" && dataset.data ? (
        <DetailsPanel workspaceId={workspaceId} exact={dataset.data} now={now} />
      ) : null}

      <LiveNote>
        {drifted ? (
          <span className="flex flex-wrap items-center gap-2 px-5 pt-2 text-muted">
            <span>The dataset changed while these pages were read.</span>
            <Button
              onClick={() => {
                refresh();
                tableElement.current?.focus();
              }}
            >
              Refresh
            </Button>
          </span>
        ) : null}
      </LiveNote>
      <LiveNote className="pt-2">
        {dataset.isError ? (
          <StaleNote error={dataset.error} onRetry={() => dataset.refetch()} />
        ) : null}
      </LiveNote>
      <LiveNote className="pt-2">
        {examples.isError && hasRows ? (
          <StaleNote
            error={examples.error}
            onRetry={() =>
              examples.isFetchNextPageError ? examples.fetchNextPage() : examples.refetch()
            }
          />
        ) : null}
      </LiveNote>

      {hasRows ? (
        <DataTable
          label="Examples"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={examples.hasNextPage}
          loadingMore={examples.isFetchingNextPage}
          onLoadMore={examples.isFetchNextPageError ? undefined : examples.fetchNextPage}
          listKey={listKey}
          tableRef={tableElement}
        />
      ) : examples.isPending || examples.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : examples.isError ? (
        <>
          <StateView kind="error" error={examples.error} onRetry={() => examples.refetch()} />
          {unknownVersion && latestLink ? <div className="px-5">{latestLink}</div> : null}
        </>
      ) : info === undefined ? (
        <StateView kind="loading" />
      ) : filtered ? (
        <StateView kind="empty" title="No example is in these splits">
          <Button
            strong
            onClick={() => {
              change((current) => ({ ...current, split: undefined }));
              versionsButton.current?.focus();
            }}
            className="-ml-2.5"
          >
            Clear filters
          </Button>
        </StateView>
      ) : beforeFirstVersion ? (
        <StateView kind="empty" title="Nothing existed at this time">
          The first version of this dataset was made later.
        </StateView>
      ) : emptyDataset ? (
        <StateView kind="empty" title="No examples yet">
          <p>
            Add examples here, or add runs from{" "}
            <Link to="/w/$workspaceId" params={{ workspaceId }} className="text-ink underline">
              Traces
            </Link>
            .
          </p>
          <Button strong onClick={() => setAdding(true)} className="-ml-2.5">
            Add examples
          </Button>
        </StateView>
      ) : (
        <StateView kind="empty" title="This version has no examples" />
      )}

      {adding ? (
        <AddExamplesDialog
          workspaceId={workspaceId}
          datasetId={datasetId}
          focusAfterClose={addButton}
          onClose={() => setAdding(false)}
          onAdded={onAdded}
        />
      ) : null}
    </>
  );
}
