/**
 * Everything about the API key lives here, so another way to authenticate could
 * replace it without touching screens. docs/ui.md section 4.2.
 *
 * The key is kept in sessionStorage: it survives a reload and dies with the tab. It
 * never goes to localStorage, a URL, a query key, a log or an error report.
 */

const STORAGE_KEY = "orrery.api-key";

// For a browser that blocks storage: the key then lasts as long as the page.
let unstored: string | null = null;

export function storedApiKey(): string | null {
  try {
    return window.sessionStorage.getItem(STORAGE_KEY) ?? unstored;
  } catch {
    return unstored;
  }
}

export function storeApiKey(key: string): void {
  try {
    window.sessionStorage.setItem(STORAGE_KEY, key);
    unstored = null;
  } catch {
    unstored = key;
  }
}

export function clearApiKey(): void {
  unstored = null;
  try {
    window.sessionStorage.removeItem(STORAGE_KEY);
  } catch {
    // Nothing was stored, then.
  }
}

/** The headers that carry a key, or none in keyless local mode. */
export function authHeaders(key: string | null = storedApiKey()): Record<string, string> {
  return key === null ? {} : { "x-api-key": key };
}
