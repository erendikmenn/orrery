import { useSyncExternalStore } from "react";

/** What the user chose. "system" means nothing was chosen: follow the browser. */
export type ThemeChoice = "system" | "paper" | "night";
export type Theme = "paper" | "night";

export const THEME_STORAGE_KEY = "orrery.theme";
const DARK_QUERY = "(prefers-color-scheme: dark)";

/** The rule of public/theme-init.js, which runs before this module can. */
export function resolveTheme(choice: ThemeChoice, prefersDark: boolean): Theme {
  if (choice === "system") {
    return prefersDark ? "night" : "paper";
  }
  return choice;
}

function parseChoice(stored: string | null): ThemeChoice {
  return stored === "paper" || stored === "night" ? stored : "system";
}

/** Storage can throw or come back empty, and then nothing was chosen. */
export function readThemeChoice(): ThemeChoice {
  try {
    return parseChoice(window.localStorage.getItem(THEME_STORAGE_KEY));
  } catch {
    return "system";
  }
}

function writeThemeChoice(choice: ThemeChoice): void {
  try {
    if (choice === "system") {
      window.localStorage.removeItem(THEME_STORAGE_KEY);
    } else {
      window.localStorage.setItem(THEME_STORAGE_KEY, choice);
    }
  } catch {
    // The choice still holds in this page. It is a convenience, not state to protect.
  }
}

function systemIsDark(): boolean {
  try {
    return window.matchMedia(DARK_QUERY).matches;
  } catch {
    return false;
  }
}

let current: ThemeChoice = "system";
const listeners = new Set<() => void>();

function show(): void {
  document.documentElement.dataset.theme = resolveTheme(current, systemIsDark());
}

function changeTo(choice: ThemeChoice): void {
  current = choice;
  show();
  for (const listener of listeners) {
    listener();
  }
}

/** Follows the stored choice and the browser from now on. Returns how to stop. */
export function startTheme(): () => void {
  changeTo(readThemeChoice());
  const onStorage = (event: StorageEvent) => {
    if (event.key === THEME_STORAGE_KEY || event.key === null) {
      changeTo(parseChoice(event.key === null ? null : event.newValue));
    }
  };
  window.addEventListener("storage", onStorage);
  const media = window.matchMedia(DARK_QUERY);
  media.addEventListener("change", show);
  return () => {
    window.removeEventListener("storage", onStorage);
    media.removeEventListener("change", show);
  };
}

/** Records the user's choice in this browser and shows it. */
export function chooseTheme(choice: ThemeChoice): void {
  writeThemeChoice(choice);
  changeTo(choice);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useThemeChoice(): ThemeChoice {
  return useSyncExternalStore(subscribe, () => current);
}
