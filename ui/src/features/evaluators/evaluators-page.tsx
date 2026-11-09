import { Link, useParams } from "@tanstack/react-router";
import { useMemo, useState } from "react";

import { STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { type Evaluator, useCredentials, useEvaluatorList } from "./queries.ts";

const GRID = "minmax(180px, 2fr) 90px minmax(140px, 2fr) 70px 100px";
const MIN_WIDTH = 620;
const FROM = "/w/$workspaceId/evaluators";

function columnsFor(workspaceId: string, now: number): DataColumn<Evaluator>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/evaluators/$evaluatorId"
          params={{ workspaceId, evaluatorId: row.id }}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "kind",
      header: "Kind",
      cell: (row) => <MonoValue>{row.kind}</MonoValue>,
    },
    {
      id: "keys",
      header: "Feedback keys",
      cell: (row) => (
        <span className="truncate font-mono text-label text-muted">
          {row.feedback_keys?.join(", ") || MISSING}
        </span>
      ),
    },
    {
      id: "revision",
      header: "Revision",
      align: "right",
      cell: (row) => <MonoValue>{row.revision.toLocaleString("en-US")}</MonoValue>,
    },
    {
      id: "updated",
      header: "Updated",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.updated_at} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: Evaluator) => row.id;

/** What an empty list leaves to do. A judge needs a credential before anything else. */
function NoEvaluators({ workspaceId }: { workspaceId: string }) {
  const credentials = useCredentials(workspaceId);
  const noCredential = credentials.data?.items.length === 0;
  return (
    <StateView kind="empty" title="No evaluators yet">
      <p>An evaluator scores runs: an LLM judge with your provider key, or Python code.</p>
      {noCredential ? (
        <p>
          An LLM judge needs a provider credential first.{" "}
          <Link
            to="/w/$workspaceId/settings/credentials"
            params={{ workspaceId }}
            className="text-ink underline"
          >
            Add one in Settings
          </Link>
          .
        </p>
      ) : null}
      <Link
        to="/w/$workspaceId/evaluators/new"
        params={{ workspaceId }}
        className={STANDALONE_LINK}
      >
        New evaluator
      </Link>
    </StateView>
  );
}

export function EvaluatorsPage() {
  const { workspaceId } = useParams({ from: FROM });
  const { evaluators, rows } = useEvaluatorList(workspaceId);
  const [now] = useState(() => Date.now());
  const columns = useMemo(() => columnsFor(workspaceId, now), [workspaceId, now]);
  const hasRows = rows.length > 0;

  return (
    <>
      <PageHeader title="Evaluators" />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <output>
          {evaluators.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {evaluators.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Link
          to="/w/$workspaceId/evaluators/new"
          params={{ workspaceId }}
          className={STANDALONE_LINK}
        >
          New evaluator
        </Link>
        <Link to="/w/$workspaceId/rules" params={{ workspaceId }} className={STANDALONE_LINK}>
          Rules
        </Link>
      </div>
      {evaluators.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={evaluators.error}
            onRetry={() =>
              evaluators.isFetchNextPageError ? evaluators.fetchNextPage() : evaluators.refetch()
            }
          />
        </div>
      ) : null}
      {hasRows ? (
        <DataTable
          label="Evaluators"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={evaluators.hasNextPage}
          loadingMore={evaluators.isFetchingNextPage}
          onLoadMore={evaluators.isFetchNextPageError ? undefined : evaluators.fetchNextPage}
        />
      ) : evaluators.isPending ? (
        <StateView kind="loading" />
      ) : evaluators.isError ? (
        <StateView kind="error" error={evaluators.error} onRetry={() => evaluators.refetch()} />
      ) : (
        <NoEvaluators workspaceId={workspaceId} />
      )}
    </>
  );
}
