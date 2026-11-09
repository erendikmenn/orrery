/**
 * happy-dom lays nothing out, so a scrolling element has no size and a virtualized table
 * shows no rows. This gives every element one, and returns how to take it back.
 */
export function giveElementsASize(width: number, height: number): () => void {
  const sizes = { clientWidth: width, clientHeight: height };
  for (const [name, value] of Object.entries(sizes)) {
    Object.defineProperty(HTMLElement.prototype, name, { configurable: true, get: () => value });
  }
  return () => {
    for (const name of Object.keys(sizes)) {
      Reflect.deleteProperty(HTMLElement.prototype, name);
    }
  };
}

/** The width a DataTable's grid needs: its tracks at their least, gaps of 12 px and 24 px of padding. */
export function gridFloor(template: string): number {
  const tracks = template.match(/minmax\([^)]*\)|\S+/g) ?? [];
  const least = tracks.reduce((sum, track) => sum + Number(/(\d+)px/.exec(track)?.[1] ?? 0), 0);
  return least + 12 * (tracks.length - 1) + 24;
}
