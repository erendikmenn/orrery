// Divs with table roles, not <table>: rows sit at absolute positions, and in one Chromium
// profile <tr> elements laid out that way cost about ten times the style work per frame
// of fast scrolling. docs/ui.md section 2.5.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { type RowData, createColumnHelper, tableFeatures, useTable } from "@tanstack/react-table";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
  type Ref,
  useEffect,
  useMemo,
  useRef,
} from "react";

import { rowSurface } from "./row-surface.ts";

const ROW_HEIGHT = 44;
const OVERSCAN = 10;
/** How many rows before the end the next page is asked for. */
const LOAD_AHEAD = 15;

const features = tableFeatures({});

export type DataColumn<Row> = {
  id: string;
  header: string;
  /** Numbers are right aligned, as the column head above them. */
  align?: "right";
  /** Present on a column the server can sort by. */
  sortField?: string;
  /** This column holds the row's ROW_LINK. */
  opensRow?: true;
  cell: (row: Row) => ReactNode;
};

export type TableSort = { field: string; direction: "asc" | "desc" };

export type DataTableProps<Row> = {
  /** The accessible name of the table. */
  label: string;
  columns: DataColumn<Row>[];
  data: Row[];
  getRowId: (row: Row) => string;
  /** The value of grid-template-columns. */
  template: string;
  /** Below this width the table scrolls inside its wrapper, never the page. */
  minWidth: number;
  sort?: TableSort;
  onSort?: (field: string) => void;
  selectedRowId?: string;
  /** Whether a row's own text is in accent. */
  rowHasAttention?: (row: Row) => boolean;
  hasMore?: boolean;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  /** When this changes the rows are another list, so scrolling starts from the top. */
  listKey?: string;
  /** The table itself, which takes focus when the control that held it goes away. */
  tableRef?: Ref<HTMLDivElement>;
  /** Its rows hold no link or control, so the wrapper takes the keyboard to scroll them. */
  scrollable?: true;
};

const ARIA_SORT = { asc: "ascending", desc: "descending" } as const;

function HeaderCell<Row>({
  column,
  sort,
  onSort,
}: {
  column: DataColumn<Row>;
  sort: TableSort | undefined;
  onSort: ((field: string) => void) | undefined;
}) {
  const { sortField, header, align } = column;
  const sorted = sortField !== undefined && sort?.field === sortField;
  const alignment = align === "right" ? "text-right" : "text-left";
  return (
    <div
      role="columnheader"
      aria-sort={sorted && sort ? ARIA_SORT[sort.direction] : undefined}
      className={`min-w-0 ${alignment}`}
    >
      {sortField !== undefined && onSort ? (
        <button
          type="button"
          title={header}
          onClick={() => onSort(sortField)}
          className={`flex min-h-11 w-full items-center rounded-md hover:text-ink ${align === "right" ? "justify-end" : ""} ${sorted ? "text-ink" : ""}`}
        >
          {/* Cut like a head that cannot sort, or a long one prints over its neighbours. */}
          <span className="truncate">{header}</span>
          {sorted ? (
            <span aria-hidden="true" className="shrink-0 whitespace-pre">
              {sort?.direction === "asc" ? " ↑" : " ↓"}
            </span>
          ) : null}
        </button>
      ) : (
        <span className={`flex min-h-11 items-center ${align === "right" ? "justify-end" : ""}`}>
          {/* A head can be free text, such as a feedback key: cut, and named in full on hover. */}
          <span title={header} className="truncate">
            {header}
          </span>
        </span>
      )}
    </div>
  );
}

/**
 * Values sit above the stretched link, so a tooltip shows and text can be selected. A
 * click on one still opens the row, unless it ended a selection. A keyboard has the link.
 * A control in the row, such as a button or a checkbox, keeps its click to itself.
 */
export function openRowFromValue(event: MouseEvent<HTMLDivElement>): void {
  const opener = event.currentTarget.querySelector(".row-opener");
  const onControl =
    event.target instanceof Element && event.target.closest("a, button, input, label") !== null;
  if (opener && !onControl && window.getSelection()?.isCollapsed !== false) {
    opener.dispatchEvent(new window.MouseEvent("click", event.nativeEvent));
  }
}

/**
 * A table on TanStack Table and Virtual: only the rows in view exist, at a fixed height,
 * so the cost of scrolling does not depend on how many rows are loaded. A cell that opens
 * something holds a real link: see ROW_LINK.
 */
export function DataTable<Row extends RowData>({
  label,
  columns,
  data,
  getRowId,
  template,
  minWidth,
  sort,
  onSort,
  selectedRowId,
  rowHasAttention,
  hasMore = false,
  loadingMore = false,
  onLoadMore,
  listKey,
  tableRef,
  scrollable,
}: DataTableProps<Row>) {
  const tableColumns = useMemo(() => {
    const helper = createColumnHelper<typeof features, Row>();
    return helper.columns(
      columns.map((column) =>
        helper.display({
          id: column.id,
          header: column.header,
        }),
      ),
    );
  }, [columns]);

  const table = useTable({
    features,
    columns: tableColumns,
    data,
    getRowId: (row) => getRowId(row),
  });
  const rows = table.getRowModel().rows;
  // A row with no link of its own has nothing for a click on a value to open.
  const opensRow = columns.some((column) => column.opensRow);

  const scrollRef = useRef<HTMLDivElement>(null);
  // oxlint-disable-next-line react/incompatible-library -- no React Compiler in this build
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: OVERSCAN,
  });
  const visible = virtualizer.getVirtualItems();
  const lastVisible = visible.at(-1)?.index ?? -1;

  // In a tall window the end is near before anyone scrolls, and a page nobody asked for
  // would end the polling of the first one. It waits, unless scrolling cannot happen.
  const scrolled = (virtualizer.scrollOffset ?? 0) > 0;
  const fitsInView =
    ROW_HEIGHT + virtualizer.getTotalSize() <= (virtualizer.scrollRect?.height ?? 0);
  const readerAtEnd = lastVisible >= rows.length - LOAD_AHEAD && (scrolled || fitsInView);

  const shownList = useRef(listKey);

  useEffect(() => {
    // The positions of another list say nothing about this one, so it waits for the scroll,
    // unless nothing can scroll, as when another list's rows all fit in the window.
    const sameList = shownList.current === listKey;
    if ((sameList || fitsInView) && hasMore && !loadingMore && readerAtEnd) {
      onLoadMore?.();
    }
  }, [hasMore, loadingMore, readerAtEnd, onLoadMore, listKey, fitsInView]);

  useEffect(() => {
    if (shownList.current !== listKey) {
      shownList.current = listKey;
      virtualizer.scrollToOffset(0);
    }
  }, [listKey, virtualizer]);

  const gridStyle = { "--table-grid": template, minWidth } as CSSProperties;

  return (
    <div
      ref={scrollRef}
      tabIndex={scrollable ? 0 : undefined}
      role={scrollable ? "group" : undefined}
      aria-label={scrollable ? `${label}, scrollable` : undefined}
      className="min-h-64 flex-1 scroll-pt-15 overflow-auto px-2 pt-1 pb-6"
    >
      <div
        ref={tableRef}
        role="table"
        tabIndex={-1}
        aria-label={label}
        aria-rowcount={hasMore ? -1 : rows.length + 1}
        style={gridStyle}
      >
        <div role="rowgroup" className="sticky top-0 z-10 bg-bg text-label text-muted">
          <div
            role="row"
            aria-rowindex={1}
            className="grid items-center gap-3 px-3 [grid-template-columns:var(--table-grid)]"
          >
            {columns.map((column) => (
              <HeaderCell key={column.id} column={column} sort={sort} onSort={onSort} />
            ))}
          </div>
        </div>
        <div role="rowgroup" className="relative" style={{ height: virtualizer.getTotalSize() }}>
          {visible.map((item) => {
            const row = rows[item.index];
            if (!row) {
              return null;
            }
            const surface = rowSurface({
              selected: row.id === selectedRowId,
              attention: rowHasAttention?.(row.original),
            });
            return (
              // oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- the row's link is what a keyboard uses
              <div
                key={row.id}
                role="row"
                onClick={opensRow ? openRowFromValue : undefined}
                aria-rowindex={item.index + 2}
                aria-selected={selectedRowId === undefined ? undefined : row.id === selectedRowId}
                style={{ transform: `translateY(${item.start}px)` }}
                className={`absolute top-0 left-0 grid h-11 w-full items-center gap-3 rounded-md px-3 [grid-template-columns:var(--table-grid)] has-[.row-opener:focus-visible]:outline-2 has-[.row-opener:focus-visible]:-outline-offset-2 has-[.row-opener:focus-visible]:outline-accent ${surface}`}
              >
                {row.getAllCells().map((cell, index) => (
                  <div
                    key={cell.id}
                    role="cell"
                    className={`min-w-0 truncate ${columns[index]?.align === "right" ? "text-right" : ""}`}
                  >
                    {/* Called, not mounted: with new columns a cell's controls stay and keep focus. */}
                    {columns[index]?.opensRow ? (
                      columns[index].cell(row.original)
                    ) : (
                      <span className="relative z-1">{columns[index]?.cell(row.original)}</span>
                    )}
                  </div>
                ))}
              </div>
            );
          })}
        </div>
      </div>
      {hasMore ? (
        <p className="px-3 py-2 text-muted">{loadingMore ? "Loading more ..." : "More below"}</p>
      ) : null}
    </div>
  );
}

/**
 * What opens a row, stretched over the whole of it, whose focus ring stands for it: a real
 * link, so it can open in a new tab, or a button where the selection stays out of the URL.
 * Its column sets `opensRow`. Any other link in the row keeps its own ring.
 */
export const ROW_LINK =
  "row-opener font-medium after:absolute after:inset-0 after:content-[''] focus-visible:outline-none";
