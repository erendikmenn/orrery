// The lines of a value are a labelled group, and no HTML element is that without being a form.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { useVirtualizer } from "@tanstack/react-virtual";
import { type CSSProperties, useCallback, useMemo, useRef, useState } from "react";

import { type JsonLine, initialFolds, visibleLines } from "../api/json-lossless.ts";
import { rangeKeeping } from "./range-keeping.ts";

const INDENT_PX = 14;
/** A plain list up to this many lines, so the browser's find works on an ordinary value. */
const PLAIN_UP_TO_LINES = 200;
/** One line of mono data at the payload line height. A fold line is taller, and is measured. */
const ESTIMATED_LINE_PX = 20;
const OVERSCAN = 20;

const SCROLLER = "max-h-96 overflow-auto font-mono text-label leading-[1.55]";

type Folding = {
  folded: ReadonlySet<number>;
  onToggle: (index: number) => void;
};

function closerOf(open: string): string {
  return open === "[" ? "]" : "}";
}

function Key({ text }: { text: string | null }) {
  return text === null ? null : <span className="text-muted">&quot;{text}&quot;: </span>;
}

/** A value of the document. Strings are text: nothing in a payload is ever interpreted. */
function ScalarText({ line }: { line: JsonLine }) {
  const text = line.kind === "string" ? `"${line.text}"` : line.text;
  return (
    <span className="whitespace-pre-wrap">
      {text}
      {line.comma ? "," : ""}
    </span>
  );
}

function FoldLine({
  line,
  index,
  folded,
  lines,
  onToggle,
  style,
}: { line: JsonLine; index: number; lines: JsonLine[]; style: CSSProperties } & Folding) {
  const isFolded = folded.has(index);
  const noun = line.text === "[" ? "item" : "key";
  const size = line.size ?? 0;
  const count = `${size.toLocaleString("en-US")} ${noun}${size === 1 ? "" : "s"}`;
  const closer = closerOf(line.text);
  const comma = lines[line.closeAt ?? index]?.comma ? "," : "";
  return (
    <button
      type="button"
      aria-expanded={!isFolded}
      aria-label={`${line.key ?? "Value"}, ${count}`}
      onClick={() => onToggle(index)}
      style={style}
      className="flex min-h-11 w-full items-center gap-1 rounded-md text-left wrap-anywhere hover:bg-hover"
    >
      <span aria-hidden="true">{isFolded ? "▸" : "▾"}</span>
      <span>
        <Key text={line.key} />
        {line.text}
        {isFolded ? ` … ${closer}${comma}` : ""}
      </span>
      {isFolded ? <span className="text-muted">{count}</span> : null}
    </button>
  );
}

function Line({
  line,
  index,
  lines,
  folded,
  onToggle,
}: { line: JsonLine; index: number; lines: JsonLine[] } & Folding) {
  const style = { paddingLeft: `${line.depth * INDENT_PX}px` };
  // The outermost bracket has nothing to fold away from.
  if (line.kind === "open" && line.depth > 0) {
    return (
      <FoldLine
        line={line}
        index={index}
        lines={lines}
        folded={folded}
        onToggle={onToggle}
        style={style}
      />
    );
  }
  return (
    <div style={style} className="wrap-anywhere">
      <Key text={line.key} />
      {line.kind === "close" || line.kind === "open" ? (
        <span>
          {line.text}
          {line.comma ? "," : ""}
        </span>
      ) : (
        <ScalarText line={line} />
      )}
    </div>
  );
}

function VirtualLines({
  shown,
  lines,
  folded,
  onToggle,
  label,
}: { shown: number[]; lines: JsonLine[]; label: string } & Folding) {
  const [scrollElement, setScrollElement] = useState<HTMLDivElement | null>(null);
  // Folding moves lines to new positions, and a line's measured height goes with the line.
  const lineAt = useCallback((position: number) => shown[position] as number, [shown]);
  /** The line holding the focus, which stays in the page however far the view scrolls. */
  const focusHeld = useRef<number | null>(null);
  // oxlint-disable-next-line react/incompatible-library -- no React Compiler in this build
  const virtualizer = useVirtualizer({
    count: shown.length,
    getItemKey: lineAt,
    rangeExtractor: (range) => rangeKeeping(range, focusHeld.current ?? undefined),
    getScrollElement: () => scrollElement,
    estimateSize: () => ESTIMATED_LINE_PX,
    overscan: OVERSCAN,
    // A line that wraps is taller than the estimate. Nothing is laid out in unit tests.
    measureElement: (element) => element.getBoundingClientRect().height || ESTIMATED_LINE_PX,
  });
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- these only note where the focus is
    <div
      ref={setScrollElement}
      role="group"
      aria-label={label}
      // The scroller is the only way to reach the lines below by keyboard.
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      className={SCROLLER}
      onFocus={(event) => {
        const position = event.target.closest("[data-index]")?.getAttribute("data-index");
        focusHeld.current = position ? Number(position) : null;
      }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) {
          focusHeld.current = null;
        }
      }}
    >
      <div className="relative" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((item) => {
          const index = shown[item.index] as number;
          return (
            <div
              key={index}
              data-index={item.index}
              ref={virtualizer.measureElement}
              className="absolute top-0 left-0 w-full"
              style={{ transform: `translateY(${item.start}px)` }}
            >
              <Line
                line={lines[index] as JsonLine}
                index={index}
                lines={lines}
                folded={folded}
                onToggle={onToggle}
              />
            </div>
          );
        })}
      </div>
    </div>
  );
}

function PlainLines({
  shown,
  lines,
  folded,
  onToggle,
  label,
}: { shown: number[]; lines: JsonLine[]; label: string } & Folding) {
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- see VirtualLines
    <div role="group" aria-label={label} tabIndex={0} className={SCROLLER}>
      {shown.map((index) => (
        <Line
          key={index}
          line={lines[index] as JsonLine}
          index={index}
          lines={lines}
          folded={folded}
          onToggle={onToggle}
        />
      ))}
    </div>
  );
}

/**
 * A JSON value as lines the reader folds and unfolds, virtualized when there are many.
 * docs/ui.md section 4.7. `label` names what the value is.
 */
export function JsonView({ lines, label }: { lines: JsonLine[]; label: string }) {
  const [state, setState] = useState(() => ({
    count: lines.length,
    folded: initialFolds(lines) as ReadonlySet<number>,
  }));
  // A refreshed value keeps the reader's folds unless it has become a different document.
  if (state.count !== lines.length) {
    setState({ count: lines.length, folded: initialFolds(lines) });
  }
  const folded = state.count === lines.length ? state.folded : initialFolds(lines);

  const shown = useMemo(() => visibleLines(lines, folded), [lines, folded]);

  const onToggle = (index: number) =>
    setState((current) => {
      const next = new Set(current.folded);
      if (!next.delete(index)) {
        next.add(index);
      }
      return { ...current, folded: next };
    });

  const Lines = shown.length > PLAIN_UP_TO_LINES ? VirtualLines : PlainLines;
  return <Lines shown={shown} lines={lines} folded={folded} onToggle={onToggle} label={label} />;
}
