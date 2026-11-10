import { Link } from "@tanstack/react-router";
import { useMemo } from "react";

import { STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { type Experiment, useDatasetExperiments } from "./queries.ts";

const GRID = "minmax(180px, 2fr) 90px 70px 100px";
const MIN_WIDTH = 460;

function columnsFor(workspaceId: string, now: number): DataColumn<Experiment>[] {
  return [
    {
      id: "name",
      header: "Experiment",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/experiments/$experimentId"
          params={{ workspaceId, experimentId: row.id }}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "status",
      header: "Status",
      cell: (row) => <span className="text-muted">{row.status}</span>,
    },
    {
      id: "version",
      header: "Version",
      align: "right",
      cell: (row) => <MonoValue>{row.dataset_version ?? MISSING}</MonoValue>,
    },
    {
      id: "started",
      header: "Started",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.start_time} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: Experiment) => row.id;

export function ExperimentsPanel({
  workspaceId,
  datasetId,
  now,
}: {
  workspaceId: string;
  datasetId: string;
  now: number;
}) {
  const { experiments, rows } = useDatasetExperiments(workspaceId, datasetId);
  const columns = useMemo(() => columnsFor(workspaceId, now), [workspaceId, now]);

  return (
    <section aria-label="Experiments" className="flex flex-col gap-3 px-5 pt-3">
      {experiments.isError && rows.length > 0 ? (
        <StaleNote error={experiments.error} onRetry={() => experiments.refetch()} />
      ) : null}
      {rows.length > 0 ? (
        <div className="-mx-2 flex h-72 flex-col">
          <DataTable
            label="Experiments of this dataset"
            columns={columns}
            data={rows}
            getRowId={getRowId}
            template={GRID}
            minWidth={MIN_WIDTH}
            hasMore={experiments.hasNextPage}
            loadingMore={experiments.isFetchingNextPage}
            onLoadMore={experiments.isFetchNextPageError ? undefined : experiments.fetchNextPage}
            listKey={datasetId}
          />
        </div>
      ) : experiments.isPending ? (
        <StateView kind="loading" />
      ) : experiments.isError ? (
        <StateView kind="error" error={experiments.error} onRetry={() => experiments.refetch()} />
      ) : (
        <StateView kind="empty" title="No experiments on this dataset yet">
          <Link
            to="/w/$workspaceId/experiments/new"
            params={{ workspaceId }}
            search={{ dataset: datasetId }}
            className={STANDALONE_LINK}
          >
            New experiment
          </Link>
        </StateView>
      )}
    </section>
  );
}
