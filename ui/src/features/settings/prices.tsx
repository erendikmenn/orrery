import { useParams } from "@tanstack/react-router";
import { type ReactNode, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { SettingsFrame } from "./frame.tsx";
import { PriceDialog } from "./price-form.tsx";
import { loadedCount, useCursorList } from "./use-cursor-list.ts";

type ModelPrice = components["schemas"]["ModelPrice"];

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const GRID = "minmax(200px, 2fr) 110px 90px 90px minmax(130px, 1fr) 70px 100px 120px 90px 70px";
const MIN_WIDTH = 1202;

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

function priceCell(value: string) {
  return (
    <span title={value}>
      <MonoValue>{value}</MonoValue>
    </span>
  );
}

function priceColumns(now: number, onView: (item: ModelPrice) => void): DataColumn<ModelPrice>[] {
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
      cell: (item) => priceCell(formatPerMillion(item.input_usd_per_million)),
    },
    {
      id: "output",
      header: "Output / M",
      align: "right",
      cell: (item) => priceCell(formatPerMillion(item.output_usd_per_million)),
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
    {
      id: "view",
      header: "Details",
      cell: (item) => (
        <Button onClick={() => onView(item)} aria-label={`View ${item.model_pattern}`}>
          View
        </Button>
      ),
    },
  ];
}

function Detail({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-label text-muted">{label}</dt>
      <dd className="wrap-anywhere">{children}</dd>
    </div>
  );
}

function detailLines(details: ModelPrice["input_price_details"]) {
  const entries = Object.entries(details);
  return entries.length === 0 ? (
    <span>{MISSING}</span>
  ) : (
    <ul>
      {entries.map(([name, price]) => (
        <li key={name}>
          <MonoValue>{`${name} ${formatPerMillion(price)}`}</MonoValue>
        </li>
      ))}
    </ul>
  );
}

/**
 * Everything of a row, whose cells are cut to one line. A row opens nothing else, and a tooltip
 * reaches neither keyboards nor touch. docs/ui.md section 7.8.
 */
function PriceDetailsDialog({
  item,
  now,
  onClose,
}: {
  item: ModelPrice;
  now: number;
  onClose: () => void;
}) {
  return (
    <Dialog title="Model price" onClose={onClose}>
      <dl className="flex flex-col gap-2">
        <Detail label="Model pattern">
          <MonoValue>{item.model_pattern}</MonoValue>
        </Detail>
        <Detail label="Provider">
          {item.provider === null ? "every" : <MonoValue>{item.provider}</MonoValue>}
        </Detail>
        <Detail label="Input / M">
          <MonoValue>{formatPerMillion(item.input_usd_per_million)}</MonoValue>
        </Detail>
        <Detail label="Output / M">
          <MonoValue>{formatPerMillion(item.output_usd_per_million)}</MonoValue>
        </Detail>
        <Detail label="Input token types">{detailLines(item.input_price_details)}</Detail>
        <Detail label="Output token types">{detailLines(item.output_price_details)}</Detail>
        <Detail label="Priority">
          <MonoValue>{item.priority}</MonoValue>
        </Detail>
        <Detail label="Valid from">{validFrom(item.valid_from)}</Detail>
        <Detail label="Source">{sourceOf(item)}</Detail>
        <Detail label="Added">
          <TimeAgo value={item.created_at} now={now} />
        </Detail>
      </dl>
      <div className="mt-4 flex justify-end">
        <Button strong onClick={onClose}>
          Close
        </Button>
      </div>
    </Dialog>
  );
}

const getRowId = (item: ModelPrice) => item.id;

function PricesScreen({ workspaceId }: { workspaceId: string }) {
  const [adding, setAdding] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [viewing, setViewing] = useState<ModelPrice | null>(null);
  const newButton = useRef<HTMLButtonElement>(null);

  const { list, rows, readAt, refresh, listKey } = useCursorList<ModelPrice>({
    queryKey: workspaceKey(workspaceId, "model-prices"),
    fetchPage: (cursor, signal, limit) =>
      inWorkspace(workspaceId).get("/model-prices", {
        query: { cursor, limit },
        signal,
      }),
  });

  const columns = useMemo(() => priceColumns(readAt, setViewing), [readAt]);
  const hasRows = rows.length > 0;
  const count = list.data ? loadedCount(rows.length, "price", list.hasNextPage) : null;

  return (
    <SettingsFrame title="Model prices">
      <div className="flex min-h-0 flex-1 flex-col gap-4 pt-4">
        <div className="flex flex-wrap items-center gap-3 px-5">
          <Button ref={newButton} strong onClick={() => setAdding(true)}>
            New price
          </Button>
          <output className="min-w-0 text-muted">{count}</output>
          <output className="min-w-0 wrap-anywhere text-muted">{note}</output>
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
      {viewing ? (
        <PriceDetailsDialog item={viewing} now={readAt} onClose={() => setViewing(null)} />
      ) : null}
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
