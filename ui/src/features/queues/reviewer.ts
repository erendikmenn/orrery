const STORAGE_KEY = "orrery.reviewer";

/** The reviewer's name is a per-browser convenience: storage may throw or come back empty. */
export function readReviewer(): string {
  try {
    return window.localStorage.getItem(STORAGE_KEY) ?? "";
  } catch {
    return "";
  }
}

export function writeReviewer(name: string): void {
  try {
    if (name === "") {
      window.localStorage.removeItem(STORAGE_KEY);
    } else {
      window.localStorage.setItem(STORAGE_KEY, name);
    }
  } catch {
    // The name still holds in this page.
  }
}

/** The contract bounds a reviewer's name in UTF-8 bytes, not characters. */
const MAX_REVIEWER_BYTES = 256;

export function reviewerProblem(name: string): string | null {
  return new TextEncoder().encode(name.trim()).length > MAX_REVIEWER_BYTES
    ? `Keep the name to ${MAX_REVIEWER_BYTES} bytes.`
    : null;
}
