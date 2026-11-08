import { useParams } from "@tanstack/react-router";
import { useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { SettingsFrame } from "./frame.tsx";
import { PriceDialog } from "./price-form.tsx";
import { loadedCount, useCursorList } from "./use-cursor-list.ts";

type ModelPrice = components["schemas"]["ModelPrice"];

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const GRID = "minmax(200px, 2fr) 110px 90px 90px minmax(130px, 1fr) 70px 100px 120px 90px";
const MIN_WIDTH = 1120;

/**
 * USD per million, exact to nine decimal places. Written out rather than left to String,
 * which would give `1e-7`. Null is never drawn as 0.
 */
export function formatPerMillion(usd: number | null | undefined): string {
  if (usd === null || usd === undefined) {
    return MISSING;
  }
  return `$${usd.toFixed(9).replace(/\.?0+$/, "")}`;
}

function detailsOf(item: ModelPrice): string {
  const part = (label: string, details: ModelPrice["input_price_details"]) =>
    Object.entries(details).map(([name, price]) => `${label} ${name} ${formatPerMillion(price)}`);
  return [...part("in", item.input_price_details), ...part("out", item.output_price_details)].join(
    ", ",
  );
}

const sourceOf = (item: ModelPrice): string =>
  item.workspace_id === null ? `global, ${item.source}` : "this workspace";

function validFrom(value: string | null | undefined) {
  return value === null || value === undefined ? (
    <span>{MISSING}</span>
  ) : (
    <time dateTime={value} title={value}>
      {value.slice(0, 10)}
    </time>
  );
}

function priceColumns(now: number): DataColumn<ModelPrice>[] {
  return [
    {
      id: "pattern",
      header: "Model pattern",
      cell: (item) => (
        <span title={item.model_pattern}>
          <MonoValue>{item.model_pattern}</MonoValue>
        </span>
      ),
    },
    {
      id: "provider",
      header: "Provider",
      cell: (item) =>
        item.provider === null ? (
          <span className="text-muted">every</span>
        ) : (
          <span title={item.provider}>
            <MonoValue>{item.provider}</MonoValue>
          </span>
        ),
    },
    {
      id: "input",
      header: "Input / M",
      align: "right",
      cell: (item) => <MonoValue>{formatPerMillion(item.input_usd_per_million)}</MonoValue>,
    },
    {
      id: "output",
      header: "Output / M",
      align: "right",
      cell: (item) => <MonoValue>{formatPerMillion(item.output_usd_per_million)}</MonoValue>,
    },
    {
      id: "details",
      header: "Token types",
      cell: (item) => {
        const details = detailsOf(item);
        return details === "" ? (
          <span>{MISSING}</span>
        ) : (
          <span title={details}>
            <MonoValue>{details}</MonoValue>
          </span>
        );
      },
    },
    {
      id: "priority",
      header: "Priority",
      align: "right",
      cell: (item) => <MonoValue>{item.priority}</MonoValue>,
    },
    { id: "valid", header: "Valid from", cell: (item) => validFrom(item.valid_from) },
    { id: "source", header: "Source", cell: (item) => sourceOf(item) },
    {
      id: "added",
      header: "Added",
      cell: (item) => <TimeAgo value={item.created_at} now={now} />,
    },
  ];
}

const getRowId = (item: ModelPrice) => item.id;

function PricesScreen({ workspaceId }: { workspaceId: string }) {
  const [adding, setAdding] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const newButton = useRef<HTMLButtonElement>(null);

  const { list, rows, readAt, refresh, listKey } = useCursorList<ModelPrice>({
    queryKey: workspaceKey(workspaceId, "model-prices"),
    fetchPage: (cursor, signal, limit) =>
      inWorkspace(workspaceId).get("/model-prices", {
        query: { cursor, limit },
        signal,
      }),
  });

  const columns = useMemo(() => priceColumns(readAt), [readAt]);
  const hasRows = rows.length > 0;
  const count = list.data ? loadedCount(rows.length, "price", list.hasNextPage) : null;

  return (
    <SettingsFrame title="Model prices">
      <div className="flex flex-1 flex-col gap-4 pt-4">
        <div className="flex flex-wrap items-center gap-3 px-5">
          <Button ref={newButton} strong onClick={() => setAdding(true)}>
            New price
          </Button>
          <output className="min-w-0 wrap-anywhere text-muted">{note ?? count}</output>
        </div>
        {list.isError && hasRows ? (
          <StaleNote
            error={list.error}
            focusOnRetry={newButton}
            onRetry={() => (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch())}
          />
        ) : null}
        {hasRows ? (
          <DataTable
            label="Model prices"
            columns={columns}
            data={rows}
            getRowId={getRowId}
            template={GRID}
            minWidth={MIN_WIDTH}
            hasMore={list.hasNextPage}
            loadingMore={list.isFetchingNextPage}
            onLoadMore={list.isFetchNextPageError ? undefined : list.fetchNextPage}
            listKey={listKey}
          />
        ) : list.isPending ? (
          <StateView kind="loading" />
        ) : list.isError ? (
          <StateView
            kind="error"
            error={list.error}
            focusOnRetry={newButton}
            onRetry={() => void list.refetch()}
          />
        ) : (
          <StateView kind="empty" title="No model prices yet">
            Without a price, a run&apos;s cost stays unknown. Add one with New price. Operators can
            also import prices with orrery admin sync-prices.
          </StateView>
        )}
      </div>
      {adding ? (
        <PriceDialog
          workspaceId={workspaceId}
          onClose={() => setAdding(false)}
          onConflict={refresh}
          onCreated={(pattern) => {
            setAdding(false);
            setNote(`Price for ${pattern} added. It applies to events received from now on.`);
            refresh();
          }}
        />
      ) : null}
    </SettingsFrame>
  );
}

/** The workspace's model prices. docs/ui.md section 7.8. */
export function ModelPricesPage() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/settings/prices" });
  return <PricesScreen key={workspaceId} workspaceId={workspaceId} />;
}
