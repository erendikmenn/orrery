/** When a reservation ends, as a plain time of day in this browser's zone. */
export function clockTime(timestamp: string): string {
  const date = new Date(timestamp);
  return Number.isNaN(date.getTime())
    ? timestamp
    : date.toLocaleTimeString("en-GB", { hour12: false });
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  const kib = bytes / 1024;
  return kib < 1024 ? `${kib.toFixed(1)} KiB` : `${(kib / 1024).toFixed(1)} MiB`;
}

/** Whether a pending item's reservation is still running at `now`. */
export function isReserved(reservedUntil: string | null | undefined, now: number): boolean {
  if (reservedUntil === null || reservedUntil === undefined) {
    return false;
  }
  const end = Date.parse(reservedUntil);
  return !Number.isNaN(end) && end > now;
}
