// Divs with grid roles: a treegrid's rows are virtualized at absolute positions, as
// docs/ui.md section 2.5 says of tables.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { Link, useNavigate } from "@tanstack/react-router";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  type CSSProperties,
  type KeyboardEvent,
  type MouseEvent,
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { openRowFromValue } from "../../design/data-table.tsx";
import { MISSING, formatDuration } from "../../design/format.ts";
import { rowSurface } from "../../design/row-surface.ts";
import { StatusText, statusOf } from "../../design/status-text.tsx";
import { rangeKeeping } from "../../design/range-keeping.ts";
import { MonoValue } from "../../design/values.tsx";
import {
  type StepRow,
  type TimeAxis,
  axisTicks,
  barGeometry,
  timeAxis,
  visibleRowIndexes,
} from "./trace-model.ts";
import type { LoadedTrace } from "./use-trace.ts";

const ROW_HEIGHT = 44;
/** The sticky column heads, which the rows scroll beneath. */
const HEADER_HEIGHT = 34;
/**
 * Where the rows start in the scroller, and how much of its top they cannot be read under:
 * its 8 px of top padding, then the column heads, which stick inside that padding.
 */
const ROWS_START = 8 + HEADER_HEIGHT;
const OVERSCAN = 12;
const TEMPLATE = "210px minmax(0, 1fr) 64px";
const MIN_WIDTH = 540;
const INDENT_PX = 16;
/** Past this the name would have no room left: aria-level still carries the true depth. */
const MAX_INDENT_PX = 120;

/** Where the bars are across the rows: the tracks of TEMPLATE, its gaps and the row's padding. */
const BARS: CSSProperties = { left: 12 + 210 + 12, right: 12 + 64 + 12 };

const playheadPercent = (ms: number, axis: TimeAxis): number =>
  Math.min(Math.max(((ms - axis.startMs) / axis.spanMs) * 100, 0), 100);

type StepTreeProps = {
  trace: LoadedTrace;
  workspaceId: string;
  traceId: string;
  selectedId: string | null;
  /** Where the current step is, so it is in view when the tree first opens. */
  initialStepId: string | null;
  /** The moment that plays, which the bars show as a line; null when nothing plays. */
  playheadMs?: number | null;
};

function timeText(row: StepRow): string {
  if (row.placeholder) {
    return MISSING;
  }
  return row.status === "pending" ? "running" : formatDuration(row.latencyMs);
}

/** A status other than ok or running is said in a word: it is never the colour alone. */
function statusToSay(row: StepRow): boolean {
  return !row.placeholder && row.status !== "success" && row.status !== "pending";
}

function NameCell({
  row,
  expanded,
  selected,
  workspaceId,
  traceId,
  onToggle,
}: {
  row: StepRow;
  expanded: boolean;
  selected: boolean;
  workspaceId: string;
  traceId: string;
  onToggle: (id: string) => void;
}) {
  const attention = statusOf(row.status, row.placeholder).attention;
  const nameColor = attention ? "text-accent" : row.placeholder ? "text-muted" : "";
  return (
    <div
      role="gridcell"
      className="flex min-w-0 items-center"
      style={{ paddingLeft: Math.min(row.depth * INDENT_PX, MAX_INDENT_PX) }}
    >
      {row.hasChildren ? (
        <button
          type="button"
          tabIndex={-1}
          aria-label={`${expanded ? "Collapse" : "Expand"} ${row.name ?? "step"}`}
          onClick={() => onToggle(row.id)}
          className="relative z-1 -my-1.5 -ml-3 flex size-11 flex-none items-center justify-center rounded-md text-muted hover:bg-hover hover:text-ink"
        >
          <span aria-hidden="true">{expanded ? "▾" : "▸"}</span>
        </button>
      ) : (
        <span aria-hidden="true" className="-ml-3 w-11 flex-none" />
      )}
      <div className="min-w-0 flex-1">
        <Link
          to="/w/$workspaceId/traces/$traceId"
          params={{ workspaceId, traceId }}
          search={{ step: row.id }}
          replace
          tabIndex={-1}
          title={row.name ?? undefined}
          className={`row-opener block truncate after:absolute after:inset-0 after:content-[''] focus-visible:outline-none ${nameColor} ${selected ? "font-semibold" : "font-normal"}`}
        >
          {row.placeholder ? "not received" : (row.name ?? "unnamed")}
        </Link>
        {statusToSay(row) || row.note ? (
          <span title={row.note ?? undefined} className="block truncate text-label">
            {statusToSay(row) ? <StatusText status={row.status} /> : null}
            {statusToSay(row) && row.note ? <span className="text-muted"> · </span> : null}
            {row.note ? <span className="text-muted">{row.note}</span> : null}
          </span>
        ) : null}
      </div>
    </div>
  );
}

function BarCell({ row, axis }: { row: StepRow; axis: TimeAxis }) {
  const geometry = barGeometry(row, axis);
  const failed = statusOf(row.status).attention;
  return (
    <div role="gridcell" className="relative z-1">
      {geometry ? (
        <span aria-hidden="true" className="relative block h-2.5 overflow-x-clip">
          <span
            className={`absolute inset-y-0 min-w-0.5 rounded-[3px] ${failed ? "bg-accent" : "bg-bar"}`}
            style={{ left: `${geometry.leftPercent}%`, width: `${geometry.widthPercent}%` }}
          />
        </span>
      ) : null}
    </div>
  );
}

type StepRowViewProps = {
  row: StepRow;
  axis: TimeAxis;
  position: number;
  selected: boolean;
  expanded: boolean;
  tabbable: boolean;
  top: number;
  workspaceId: string;
  traceId: string;
  onToggle: (id: string) => void;
  onActivate: (id: string) => void;
  registerRow: (id: string, element: HTMLDivElement | null) => void;
};

/** Memoized: only the rows on show exist, but a poll must not repaint them for nothing. */
const StepRowView = memo(function StepRowView({
  row,
  axis,
  position,
  selected,
  expanded,
  tabbable,
  top,
  workspaceId,
  traceId,
  onToggle,
  onActivate,
  registerRow,
}: StepRowViewProps) {
  const surface = rowSurface({
    selected,
    attention: statusOf(row.status, row.placeholder).attention,
  });
  return (
    // oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- the treegrid's keys are on its root
    <div
      ref={(element) => registerRow(row.id, element)}
      role="row"
      tabIndex={tabbable ? 0 : -1}
      data-step={row.id}
      aria-rowindex={position + 2}
      aria-level={row.depth + 1}
      aria-selected={selected}
      aria-expanded={row.hasChildren ? expanded : undefined}
      onFocus={() => onActivate(row.id)}
      onClick={(event: MouseEvent<HTMLDivElement>) => {
        onActivate(row.id);
        openRowFromValue(event);
      }}
      style={{ transform: `translateY(${top}px)` }}
      className={`absolute top-0 left-0 grid h-11 w-full items-center gap-3 rounded-md px-3 [grid-template-columns:var(--steps-grid)] ${surface}`}
    >
      <NameCell
        row={row}
        expanded={expanded}
        selected={selected}
        workspaceId={workspaceId}
        traceId={traceId}
        onToggle={onToggle}
      />
      <BarCell row={row} axis={axis} />
      <div role="gridcell" className="relative z-1 truncate text-right text-muted">
        <MonoValue>{timeText(row)}</MonoValue>
      </div>
    </div>
  );
});

const onAControl = (event: KeyboardEvent<HTMLDivElement>): boolean =>
  event.target instanceof Element && event.target.closest("a, button") !== null;

/**
 * The tree and the waterfall, one row per step. A treegrid: Up, Down, PageUp and PageDown
 * move, Left and Right collapse and expand, Enter selects (docs/ui.md section 2.6). Only
 * the rows in view exist, so its cost does not depend on the size of the trace.
 */
function idOfFirstVisible(
  rows: StepRow[],
  visible: number[],
  items: { index: number }[],
): string | undefined {
  const index = visible[items[0]?.index ?? -1];
  return index === undefined ? undefined : (rows[index] as StepRow).id;
}

export function StepTree({
  trace,
  workspaceId,
  traceId,
  selectedId,
  initialStepId,
  playheadMs = null,
}: StepTreeProps) {
  const { rows } = trace;
  const navigate = useNavigate({ from: "/w/$workspaceId/traces/$traceId" });
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set());
  const [activeId, setActiveId] = useState<string | null>(null);

  const visible = useMemo(() => visibleRowIndexes(rows, collapsed), [rows, collapsed]);
  const positionOf = useMemo(() => {
    const positions = new Map<string, number>();
    visible.forEach((index, position) => positions.set((rows[index] as StepRow).id, position));
    return positions;
  }, [visible, rows]);

  const scrollRef = useRef<HTMLDivElement>(null);
  /** The row holding the focus, which stays in the page however far the view scrolls. */
  const focusHeld = useRef<string | null>(null);
  // oxlint-disable-next-line react/incompatible-library -- no React Compiler in this build
  const virtualizer = useVirtualizer({
    count: visible.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: OVERSCAN,
    scrollMargin: ROWS_START,
    scrollPaddingStart: ROWS_START,
    rangeExtractor: (range) =>
      rangeKeeping(
        range,
        focusHeld.current === null ? undefined : positionOf.get(focusHeld.current),
      ),
  });

  const rowElements = useRef(new Map<string, HTMLDivElement>());
  const focusWanted = useRef<string | null>(null);

  const focusRow = (element: HTMLDivElement | undefined) => {
    element?.focus({ preventScroll: true });
    focusWanted.current = element ? null : focusWanted.current;
  };

  const registerRow = useRef((id: string, element: HTMLDivElement | null) => {
    if (element) {
      rowElements.current.set(id, element);
      if (focusWanted.current === id) {
        focusRow(element);
      }
    } else {
      rowElements.current.delete(id);
    }
  }).current;

  // The current step is in view once, when the tree opens. A poll does not move anything.
  const shownInitial = useRef(false);
  useEffect(() => {
    const position = initialStepId ? positionOf.get(initialStepId) : undefined;
    if (!shownInitial.current && position !== undefined) {
      shownInitial.current = true;
      virtualizer.scrollToIndex(position, { align: "auto" });
    }
  }, [initialStepId, positionOf, virtualizer]);

  const toggle = useRef((id: string) => {
    setCollapsed((current) => {
      const next = new Set(current);
      if (!next.delete(id)) {
        next.add(id);
      }
      return next;
    });
  }).current;

  const activate = useRef((id: string) => {
    focusHeld.current = id;
    setActiveId(id);
  }).current;

  const select = (id: string) =>
    void navigate({ search: (current) => ({ ...current, step: id }), replace: true });

  const moveTo = (position: number) => {
    const index = visible[position];
    if (index === undefined) {
      return;
    }
    const id = (rows[index] as StepRow).id;
    setActiveId(id);
    virtualizer.scrollToIndex(position, { align: "auto" });
    const element = rowElements.current.get(id);
    if (element) {
      focusRow(element);
    } else {
      // Not in the DOM yet: it takes the focus when it is added.
      focusWanted.current = id;
    }
  };

  /** A screenful of rows, for PageUp and PageDown. */
  const pageRows = (): number =>
    Math.max(1, Math.floor(((scrollRef.current?.clientHeight ?? 0) - ROWS_START) / ROW_HEIGHT));

  const parentPosition = (position: number): number => {
    const depth = (rows[visible[position] as number] as StepRow).depth;
    for (let at = position - 1; at >= 0; at -= 1) {
      if ((rows[visible[at] as number] as StepRow).depth < depth) {
        return at;
      }
    }
    return position;
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) {
      return;
    }
    const element = event.target instanceof Element ? event.target.closest("[data-step]") : null;
    const id = element?.getAttribute("data-step");
    const position = id ? positionOf.get(id) : undefined;
    if (!id || position === undefined) {
      return;
    }
    const row = rows[visible[position] as number] as StepRow;
    const isExpanded = row.hasChildren && !collapsed.has(row.id);
    const onLast = visible.length - 1;
    let handled = true;
    switch (event.key) {
      case "ArrowDown":
        moveTo(Math.min(position + 1, onLast));
        break;
      case "ArrowUp":
        moveTo(Math.max(position - 1, 0));
        break;
      case "PageDown":
        moveTo(Math.min(position + pageRows(), onLast));
        break;
      case "PageUp":
        moveTo(Math.max(position - pageRows(), 0));
        break;
      case "Home":
        moveTo(0);
        break;
      case "End":
        moveTo(onLast);
        break;
      case "ArrowRight":
        if (row.hasChildren && !isExpanded) {
          toggle(row.id);
        } else if (isExpanded) {
          moveTo(position + 1);
        }
        break;
      case "ArrowLeft":
        if (isExpanded) {
          toggle(row.id);
        } else {
          moveTo(parentPosition(position));
        }
        break;
      case "Enter":
        if (onAControl(event)) {
          return;
        }
        select(id);
        break;
      default:
        handled = false;
    }
    if (handled) {
      event.preventDefault();
    }
  };

  const items = virtualizer.getVirtualItems();
  const idAt = (position: number) => (rows[visible[position] as number] as StepRow).id;
  const inView = (id: string | null) => items.some((item) => idAt(item.index) === id);
  // A row in view is always tabbable: the keyboard's own place when that is on screen,
  // else the selected step, else the first row shown.
  const tabId = inView(activeId)
    ? activeId
    : inView(selectedId)
      ? selectedId
      : idOfFirstVisible(rows, visible, items);

  // Memoized so a poll that changes nothing leaves the row components as they are.
  const axis = useMemo(() => timeAxis(trace, trace.readAt), [trace]);
  const ticks = axisTicks(axis.spanMs);
  const gridStyle = { "--steps-grid": TEMPLATE, minWidth: MIN_WIDTH } as CSSProperties;

  return (
    <div
      ref={scrollRef}
      role="group"
      aria-label="Steps, scrollable"
      // Tabbable: below 540 px the Time column is off to the side, and this reaches it.
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      className="min-h-0 flex-1 overflow-auto px-2 pt-2 pb-6"
    >
      <div
        role="treegrid"
        tabIndex={-1}
        aria-label="Steps"
        aria-rowcount={visible.length + 1}
        onKeyDown={onKeyDown}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) {
            focusHeld.current = null;
          }
        }}
        style={gridStyle}
      >
        <div role="rowgroup" className="sticky top-0 z-10 bg-bg text-label text-muted">
          <div
            role="row"
            aria-rowindex={1}
            style={{ height: HEADER_HEIGHT }}
            className="grid items-center gap-3 px-3 [grid-template-columns:var(--steps-grid)]"
          >
            <span role="columnheader">Step</span>
            <span role="columnheader" className="flex justify-between font-mono text-axis">
              {ticks.map((tick, index) => (
                // Five fixed places on the axis.
                // oxlint-disable-next-line react/no-array-index-key
                <span key={index}>{tick}</span>
              ))}
            </span>
            <span role="columnheader" className="text-right">
              Time
            </span>
          </div>
        </div>
        <div role="rowgroup" className="relative" style={{ height: virtualizer.getTotalSize() }}>
          {playheadMs === null ? null : (
            <div
              aria-hidden="true"
              className="pointer-events-none absolute inset-y-0 z-2"
              style={BARS}
            >
              <span
                data-playhead=""
                className="absolute inset-y-0 w-0.5 -translate-x-1/2 bg-mark"
                style={{ left: `${playheadPercent(playheadMs, axis)}%` }}
              />
            </div>
          )}
          {items.map((item) => {
            const row = rows[visible[item.index] as number] as StepRow;
            return (
              <StepRowView
                key={row.id}
                row={row}
                axis={axis}
                position={item.index}
                selected={row.id === selectedId}
                expanded={row.hasChildren && !collapsed.has(row.id)}
                tabbable={row.id === tabId}
                top={item.start - ROWS_START}
                workspaceId={workspaceId}
                traceId={traceId}
                onToggle={toggle}
                onActivate={activate}
                registerRow={registerRow}
              />
            );
          })}
        </div>
      </div>
    </div>
  );
}
