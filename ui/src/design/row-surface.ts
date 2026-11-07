/**
 * The surface of a row. Paper accent on `sel` is 4.28:1, below the 4.5:1 rule, so a
 * selected row whose text is accent sits on `soft`. docs/ui.md section 2.3.
 */
export function rowSurface(state: { selected?: boolean; attention?: boolean }): string {
  if (state.selected) {
    return state.attention ? "bg-soft" : "bg-sel";
  }
  return "hover:bg-hover";
}
