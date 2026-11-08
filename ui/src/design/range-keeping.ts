import { type Range, defaultRangeExtractor } from "@tanstack/react-virtual";

/**
 * The rows a virtualized list keeps in the page: the ones in range, and the one holding
 * the focus. Scrolling a focused element out of the range would otherwise remove it, and
 * the browser drops the keyboard's place to the body (docs/ui.md section 2.6).
 */
export function rangeKeeping(range: Range, kept: number | undefined): number[] {
  const indexes = defaultRangeExtractor(range);
  if (kept === undefined || kept >= range.count || indexes.includes(kept)) {
    return indexes;
  }
  return [...indexes, kept].sort((a, b) => a - b);
}
