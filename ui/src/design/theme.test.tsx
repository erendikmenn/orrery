import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import indexHtml from "../../index.html?raw";
import themeInit from "../../public/theme-init.js?raw";
import { ThemeControl } from "./theme-control.tsx";
import {
  THEME_STORAGE_KEY,
  type ThemeChoice,
  chooseTheme,
  readThemeChoice,
  resolveTheme,
  startTheme,
} from "./theme.ts";

type FakeMedia = {
  matches: boolean;
  addEventListener: (type: string, listener: () => void) => void;
  removeEventListener: (type: string, listener: () => void) => void;
  change: (matches: boolean) => void;
};

function fakeMedia(matches: boolean): FakeMedia {
  const listeners = new Set<() => void>();
  const media: FakeMedia = {
    matches,
    addEventListener: (_type, listener) => listeners.add(listener),
    removeEventListener: (_type, listener) => listeners.delete(listener),
    change(next) {
      media.matches = next;
      for (const listener of listeners) {
        listener();
      }
    },
  };
  return media;
}

function useSystem(dark: boolean): FakeMedia {
  const media = fakeMedia(dark);
  vi.stubGlobal("matchMedia", () => media);
  return media;
}

function blockStorage() {
  const blocked = () => {
    throw new Error("storage is blocked");
  };
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(blocked);
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(blocked);
  vi.spyOn(Storage.prototype, "removeItem").mockImplementation(blocked);
}

/** Runs public/theme-init.js against a fake page and says what it set. */
function runInitScript(stored: string | null, dark: boolean, storageThrows = false) {
  const root = { dataset: {} as { theme?: string } };
  const fakeWindow = {
    localStorage: {
      getItem: () => {
        if (storageThrows) {
          throw new Error("storage is blocked");
        }
        return stored;
      },
    },
    matchMedia: () => ({ matches: dark }),
  };
  // oxlint-disable-next-line no-new-func -- running the file itself is the point
  new Function("window", "document", themeInit)(fakeWindow, { documentElement: root });
  return root.dataset.theme;
}

const shownTheme = () => document.documentElement.dataset.theme;
let stop = () => {};

beforeEach(() => {
  window.localStorage.clear();
  delete document.documentElement.dataset.theme;
});

afterEach(() => {
  stop();
  stop = () => {};
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("resolveTheme", () => {
  it("follows the browser when the user chose System", () => {
    expect(resolveTheme("system", false)).toBe("paper");
    expect(resolveTheme("system", true)).toBe("night");
  });

  it("gives the user's choice over the browser's", () => {
    expect(resolveTheme("paper", true)).toBe("paper");
    expect(resolveTheme("night", false)).toBe("night");
  });
});

describe("the script that runs before first paint", () => {
  const cases: [string | null, boolean, ThemeChoice][] = [
    [null, false, "paper"],
    [null, true, "paper"],
    ["system", false, "system"],
    ["system", true, "system"],
    ["paper", false, "paper"],
    ["paper", true, "paper"],
    ["night", false, "night"],
    ["night", true, "night"],
    ["nonsense", false, "paper"],
    ["nonsense", true, "paper"],
  ];

  it("agrees with resolveTheme in every case", () => {
    for (const [stored, dark, choice] of cases) {
      expect(runInitScript(stored, dark)).toBe(resolveTheme(choice, dark));
    }
  });

  it("treats blocked storage as nothing chosen", () => {
    expect(runInitScript("night", false, true)).toBe("paper");
    expect(runInitScript("system", true, true)).toBe("paper");
  });

  it("is loaded as a same-origin file before the app and any stylesheet", () => {
    const head = indexHtml.slice(0, indexHtml.indexOf("</head>"));
    expect(head).toContain('<script src="/theme-init.js"></script>');
    expect(head).not.toMatch(/<link|<style/);
    expect(indexHtml).not.toMatch(/<script>/);
  });
});

describe("startTheme", () => {
  it("defaults to paper, also in a browser that prefers dark", () => {
    const media = useSystem(true);
    stop = startTheme();
    expect(shownTheme()).toBe("paper");
    media.change(false);
    media.change(true);
    expect(shownTheme()).toBe("paper");
  });

  it("follows the browser once System is chosen", () => {
    const media = useSystem(false);
    window.localStorage.setItem(THEME_STORAGE_KEY, "system");
    stop = startTheme();
    media.change(true);
    expect(shownTheme()).toBe("night");
    media.change(false);
    expect(shownTheme()).toBe("paper");
  });

  it("stops following the browser once the user chooses again", () => {
    const media = useSystem(false);
    window.localStorage.setItem(THEME_STORAGE_KEY, "system");
    stop = startTheme();
    chooseTheme("paper");
    media.change(true);
    expect(shownTheme()).toBe("paper");
  });

  it("shows a stored choice", () => {
    useSystem(false);
    window.localStorage.setItem(THEME_STORAGE_KEY, "night");
    stop = startTheme();
    expect(shownTheme()).toBe("night");
  });

  it("takes a choice made in another tab", () => {
    useSystem(false);
    stop = startTheme();
    window.dispatchEvent(
      new StorageEvent("storage", { key: THEME_STORAGE_KEY, newValue: "night" }),
    );
    expect(shownTheme()).toBe("night");
  });
});

describe("a browser that blocks storage", () => {
  it("reads as nothing chosen", () => {
    blockStorage();
    expect(readThemeChoice()).toBe("paper");
  });

  it("still applies a choice for this page", () => {
    useSystem(false);
    blockStorage();
    stop = startTheme();
    expect(() => chooseTheme("night")).not.toThrow();
    expect(shownTheme()).toBe("night");
  });
});

describe("ThemeControl", () => {
  it("shows the pressed choice with a fill and an underline, not colour alone", () => {
    useSystem(false);
    stop = startTheme();
    render(<ThemeControl />);

    const pressed = screen.getByRole("button", { name: "Light" });

    expect(pressed.getAttribute("aria-pressed")).toBe("true");
    expect(pressed.className).toContain("aria-pressed:bg-sel");
    expect(pressed.className).toContain("aria-pressed:underline");
  });

  it("shows what is chosen, stores a choice, and forgets it on Light", () => {
    useSystem(true);
    stop = startTheme();
    render(<ThemeControl />);
    const pressed = (name: string) =>
      screen.getByRole("button", { name }).getAttribute("aria-pressed");

    expect(pressed("Light")).toBe("true");

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Night" }));
    });
    expect(pressed("Night")).toBe("true");
    expect(pressed("Light")).toBe("false");
    expect(shownTheme()).toBe("night");
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("night");

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "System" }));
    });
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("system");
    expect(shownTheme()).toBe("night");

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Light" }));
    });
    expect(shownTheme()).toBe("paper");
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
  });
});
