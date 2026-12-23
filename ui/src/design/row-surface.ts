/**
 * The surface of a row. A selected row whose text is accent sits on `soft`, so a failure
 * keeps its own ground when it is the row being read. docs/ui.md section 2.3.
 */
export function rowSurface(state: { selected?: boolean; attention?: boolean }): string {
  if (state.selected) {
    return state.attention ? "bg-soft" : "bg-sel";
  }
  return "hover:bg-hover";
}
