import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { parseJson, prettyLines } from "../api/json-lossless.ts";
import { giveElementsASize } from "../test/layout.ts";
import { JsonView } from "./json-view.tsx";

const view = (text: string) =>
  render(<JsonView lines={prettyLines(parseJson(text))} label="Input" />);

describe("a small value", () => {
  it("shows keys, strings in quotes and numbers as they were written", () => {
    view('{"name":"Acme","big":12345678901234567890,"ok":true,"none":null,"list":[1.10]}');
    const group = screen.getByRole("group", { name: "Input" });
    expect(group.textContent).toContain('"name": "Acme",');
    expect(group.textContent).toContain('"big": 12345678901234567890,');
    expect(group.textContent).toContain('"none": null,');
    expect(group.textContent).toContain("1.10");
  });

  it("shows a bare string as one line", () => {
    view('"hello"');
    expect(screen.getByRole("group", { name: "Input" }).textContent).toBe('"hello"');
  });

  it("renders text in a value as text, never as markup", () => {
    view('{"html":"<img src=x onerror=alert(1)><b>bold</b>"}');
    const group = screen.getByRole("group", { name: "Input" });
    expect(group.querySelector("img, b")).toBeNull();
    expect(group.textContent).toContain("<b>bold</b>");
  });

  it("folds a value away and says how much is inside, and unfolds it", () => {
    view('{"a":[1,2,3],"b":"after"}');
    const fold = screen.getByRole("button", { name: "a, 3 items" });
    expect(fold.getAttribute("aria-expanded")).toBe("true");
    const group = screen.getByRole("group", { name: "Input" });
    expect(group.textContent).toContain("3");

    fireEvent.click(fold);

    const folded = screen.getByRole("button", { name: "a, 3 items" });
    expect(folded.getAttribute("aria-expanded")).toBe("false");
    expect(folded.textContent).toContain("3 items");
    expect(group.textContent).not.toMatch(/2,\s*3/);
    expect(group.textContent).toContain('"b": "after"');

    fireEvent.click(folded);
    expect(group.textContent).toContain("2,");
  });

  it("puts a comma after a folded entry that had one", () => {
    view('{"a":{"x":1},"b":2}');
    fireEvent.click(screen.getByRole("button", { name: "a, 1 key" }));
    expect(screen.getByRole("button", { name: "a, 1 key" }).textContent).toContain("},");
  });
});

describe("a large value", () => {
  let restore: () => void;

  beforeEach(() => {
    restore = giveElementsASize(600, 384);
  });

  afterEach(() => restore());

  const items = Array.from({ length: 2000 }, (_, i) => `{"n":${i}}`).join(",");
  const large = `{"items":[${items}],"other":{"x":1}}`;

  it("opens at its first level, and expanding is what reaches the rest", () => {
    view(large);
    expect(screen.getByRole("button", { name: "items, 2,000 items" })).toBeTruthy();
    expect(screen.queryByText('"n":')).toBeNull();
  });

  it("virtualizes its lines", () => {
    view(large);
    const button = screen.getByRole("button", { name: "items, 2,000 items" });
    fireEvent.click(button);
    const group = screen.getByRole("group", { name: "Input" });
    const buttons = group.querySelectorAll("button");
    expect(buttons.length).toBeGreaterThan(1);
    // 2,000 folded objects would be 2,000 buttons; only those in view exist.
    expect(buttons.length).toBeLessThan(100);
  });

  it("keeps a line's height with the line when folding moves it", () => {
    const height = (element: HTMLElement) => (element.querySelector("button") ? 44 : 20);
    const measured = vi
      .spyOn(HTMLElement.prototype, "getBoundingClientRect")
      .mockImplementation(function measure(this: HTMLElement) {
        return { height: height(this) } as DOMRect;
      });
    const wide = Array.from({ length: 400 }, (_, i) => `"k${i}":{"a":${i},"b":[1,2]}`).join(",");
    view(`{${wide}}`);
    const group = screen.getByRole("group", { name: "Input" });

    fireEvent.click(screen.getByRole("button", { name: "k0, 2 keys" }));
    fireEvent.click(screen.getByRole("button", { name: "k0, 2 keys" }));

    const placed = [...group.querySelectorAll<HTMLElement>("[data-index]")].map((element) => ({
      element,
      top: Number(/translateY\(([\d.]+)px\)/.exec(element.style.transform)?.[1]),
    }));
    for (const [position, { element, top }] of placed.slice(0, -1).entries()) {
      expect((placed[position + 1] as (typeof placed)[number]).top - top).toBe(height(element));
    }
    measured.mockRestore();
  });

  it("keeps the focused fold in the page when the lines scroll far from it", async () => {
    const wide = Array.from({ length: 400 }, (_, i) => `"k${i}":{"a":${i}}`).join(",");
    view(`{${wide}}`);
    const group = screen.getByRole("group", { name: "Input" });
    const fold = screen.getByRole("button", { name: "k0, 1 key" });
    fold.focus();

    group.scrollTop = 5000;
    fireEvent.scroll(group);

    await waitFor(() => expect(group.textContent).toContain("k250"));
    expect(fold.isConnected).toBe(true);
    expect(document.activeElement).toBe(fold);

    fold.blur();
    fireEvent.scroll(group);
    await waitFor(() => expect(fold.isConnected).toBe(false));
  });

  it("keeps the folds of a value that refreshes as the same document", () => {
    const lines = prettyLines(parseJson('{"a":[1,2]}'));
    const { rerender } = render(<JsonView lines={lines} label="Input" />);
    fireEvent.click(screen.getByRole("button", { name: "a, 2 items" }));
    act(() => rerender(<JsonView lines={prettyLines(parseJson('{"a":[3,4]}'))} label="Input" />));
    expect(screen.getByRole("button", { name: "a, 2 items" }).getAttribute("aria-expanded")).toBe(
      "false",
    );
  });

  it("starts afresh on a value of another shape", () => {
    const lines = prettyLines(parseJson('{"a":[1,2]}'));
    const { rerender } = render(<JsonView lines={lines} label="Input" />);
    fireEvent.click(screen.getByRole("button", { name: "a, 2 items" }));
    act(() => rerender(<JsonView lines={prettyLines(parseJson('{"a":[1,2,3]}'))} label="Input" />));
    expect(screen.getByRole("button", { name: "a, 3 items" }).getAttribute("aria-expanded")).toBe(
      "true",
    );
  });
});
