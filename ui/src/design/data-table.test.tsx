import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { giveElementsASize } from "../test/layout.ts";
import { DataTable, type DataColumn, ROW_LINK } from "./data-table.tsx";
import { rowSurface } from "./row-surface.ts";

type Item = { id: string; name: string; tokens: number };

const COLUMNS: DataColumn<Item>[] = [
  { id: "name", header: "Name", sortField: "name", cell: (item) => item.name },
  {
    id: "tokens",
    header: "Tokens",
    align: "right",
    sortField: "total_tokens",
    cell: (item) => item.tokens,
  },
  { id: "plain", header: "Plain", cell: () => "x" },
];

const items = (count: number): Item[] =>
  Array.from({ length: count }, (_, index) => ({
    id: `item-${index}`,
    name: `Item ${index}`,
    tokens: index,
  }));

const VIEWPORT_HEIGHT = 440;

const renderTable = (data: Item[], props: Partial<Parameters<typeof DataTable<Item>>[0]> = {}) =>
  render(
    <div>
      <DataTable
        label="Items"
        columns={COLUMNS}
        data={data}
        getRowId={(item) => item.id}
        template="1fr 80px 80px"
        minWidth={320}
        {...props}
      />
    </div>,
  );

const bodyRows = () => within(screen.getByRole("table")).getAllByRole("row").slice(1);

function scrollTo(top: number) {
  const scroller = screen.getByRole("table").parentElement as HTMLElement;
  act(() => {
    scroller.scrollTop = top;
    fireEvent.scroll(scroller);
  });
}

let removeSize = () => {};

beforeEach(() => {
  removeSize = giveElementsASize(1000, VIEWPORT_HEIGHT);
});

afterEach(() => {
  removeSize();
});

describe("DataTable", () => {
  it("renders the columns and the rows in view, with the table's name", () => {
    renderTable(items(3));

    expect(screen.getByRole("table", { name: "Items" })).toBeDefined();
    expect(screen.getAllByRole("columnheader").map((head) => head.textContent)).toEqual([
      "Name",
      "Tokens",
      "Plain",
    ]);
    expect(bodyRows()).toHaveLength(3);
    expect(screen.getByRole("cell", { name: "Item 1" })).toBeDefined();
  });

  it("keeps only the rows in view at 100,000 rows", () => {
    renderTable(items(100_000));

    // Ten rows fit, plus the overscan on the side that can scroll.
    expect(bodyRows().length).toBeLessThanOrEqual(30);
    expect(screen.getByRole("cell", { name: "Item 0" })).toBeDefined();
    expect(screen.queryByRole("cell", { name: "Item 99999" })).toBeNull();
  });

  it("reserves the full height, so the scrollbar is true", () => {
    renderTable(items(100_000));

    const body = screen.getAllByRole("rowgroup")[1] as HTMLElement;
    expect(body.style.height).toBe("4400000px");
  });

  it("moves its rows with the scroll position", () => {
    renderTable(items(100_000));

    scrollTo(44 * 50_000);

    expect(screen.getByRole("cell", { name: "Item 50000" })).toBeDefined();
    expect(screen.queryByRole("cell", { name: "Item 0" })).toBeNull();
    expect(bodyRows().length).toBeLessThanOrEqual(40);
  });

  it("places a row by its index and tells assistive technology which it is", () => {
    renderTable(items(100_000));

    scrollTo(44 * 50_000);

    const row = screen.getByRole("cell", { name: "Item 50000" }).parentElement as HTMLElement;
    expect(row.style.transform).toBe("translateY(2200000px)");
    expect(row.getAttribute("aria-rowindex")).toBe("50002");
  });

  it("does not claim a row count while more rows exist", () => {
    renderTable(items(3), { hasMore: true });

    expect(screen.getByRole("table").getAttribute("aria-rowcount")).toBe("-1");
  });

  it("counts the header row once all rows are loaded", () => {
    renderTable(items(3));

    expect(screen.getByRole("table").getAttribute("aria-rowcount")).toBe("4");
  });

  it("right aligns numbers and their head", () => {
    renderTable(items(1));

    expect(screen.getByRole("cell", { name: "0" }).className).toContain("text-right");
    expect(screen.getByRole("columnheader", { name: "Tokens" }).className).toContain("text-right");
  });
});

describe("new columns", () => {
  it("keeps a cell's controls, so what has focus stays focused", () => {
    const columns = (): DataColumn<Item>[] => [
      { id: "name", header: "Name", cell: (item) => <button>Open {item.name}</button> },
    ];
    const table = (next: DataColumn<Item>[]) => (
      <DataTable
        label="Items"
        columns={next}
        data={items(1)}
        getRowId={(item) => item.id}
        template="1fr"
        minWidth={320}
      />
    );
    const { rerender } = render(table(columns()));
    const button = screen.getByRole("button", { name: "Open Item 0" });
    button.focus();

    rerender(table(columns()));

    expect(screen.getByRole("button", { name: "Open Item 0" })).toBe(button);
    expect(document.activeElement).toBe(button);
  });
});

describe("in a short window", () => {
  it("keeps a height of its own, so rows stay on screen and the page scrolls instead", () => {
    renderTable(items(3));

    const scroller = screen.getByRole("table").parentElement as HTMLElement;

    expect(scroller.className).toContain("min-h-64");
    expect(scroller.className).not.toContain("min-h-0");
  });
});

describe("a row that opens something", () => {
  const onOpen = vi.fn<(event: MouseEvent) => void>();
  const LINKED: DataColumn<Item>[] = [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (item) => (
        <a
          href="#open"
          className={ROW_LINK}
          onClick={(event) => {
            event.preventDefault();
            onOpen(event.nativeEvent);
          }}
        >
          {item.name}
        </a>
      ),
    },
    { id: "tokens", header: "Tokens", cell: (item) => <time title="exact">{item.tokens}</time> },
  ];

  beforeEach(() => onOpen.mockClear());
  afterEach(() => vi.restoreAllMocks());

  it("draws the row's ring for its opener, and leaves another link its own", () => {
    renderTable(items(1), { columns: LINKED });
    const row = bodyRows()[0] as HTMLElement;
    expect(row.className).toContain("has-[.row-opener:focus-visible]:outline-2");
    expect(row.className).not.toContain("has-[a:focus-visible]");
  });

  it("presses a row's button from its other values, when the row opens by a button", () => {
    const pressed = vi.fn<() => void>();
    const buttonColumns: DataColumn<Item>[] = [
      {
        id: "name",
        header: "Name",
        opensRow: true,
        cell: (item) => (
          <button type="button" className={ROW_LINK} onClick={pressed}>
            {item.name}
          </button>
        ),
      },
      { id: "tokens", header: "Tokens", cell: (item) => <span>{item.tokens}</span> },
    ];
    renderTable(items(1), { columns: buttonColumns });
    fireEvent.click(screen.getByText("0"));
    expect(pressed).toHaveBeenCalledTimes(1);
  });

  it("does not press anything when a row has no opener", () => {
    const followed = vi.fn<() => void>();
    const noOpener: DataColumn<Item>[] = [
      {
        id: "name",
        header: "Name",
        cell: (item) => (
          <a
            href="#x"
            onClick={(event) => {
              event.preventDefault();
              followed();
            }}
          >
            {item.name}
          </a>
        ),
      },
      { id: "tokens", header: "Tokens", cell: (item) => <span>{item.tokens}</span> },
    ];
    renderTable(items(1), { columns: noOpener });
    fireEvent.click(screen.getByText("0"));
    expect(followed).not.toHaveBeenCalled();
  });

  it("lifts other values above the stretched link, for their tooltip and selection", () => {
    renderTable(items(1), { columns: LINKED });

    expect(screen.getByTitle("exact").parentElement?.className).toContain("z-1");
    const link = screen.getByRole("link", { name: "Item 0" });
    expect(link.parentElement?.className).not.toContain("relative");
  });

  it("still opens from a click on a value, with its modifier keys", () => {
    renderTable(items(1), { columns: LINKED });

    fireEvent.click(screen.getByTitle("exact"), { ctrlKey: true });

    expect(onOpen).toHaveBeenCalledTimes(1);
    expect(onOpen.mock.calls[0]?.[0].ctrlKey).toBe(true);
  });

  it("opens once from a click on the link", () => {
    renderTable(items(1), { columns: LINKED });

    fireEvent.click(screen.getByRole("link", { name: "Item 0" }));

    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("leaves a click on a button in the row to that button", () => {
    const pressed = vi.fn<() => void>();
    const withButton: DataColumn<Item>[] = [
      ...LINKED,
      {
        id: "act",
        header: "Act",
        cell: () => (
          <button type="button" onClick={pressed}>
            Do
          </button>
        ),
      },
    ];
    renderTable(items(1), { columns: withButton });

    fireEvent.click(screen.getByRole("button", { name: "Do" }));

    expect(pressed).toHaveBeenCalledTimes(1);
    expect(onOpen).not.toHaveBeenCalled();
  });

  it("does not open when the click ends a text selection", () => {
    vi.spyOn(window, "getSelection").mockReturnValue({ isCollapsed: false } as Selection);
    renderTable(items(1), { columns: LINKED });

    fireEvent.click(screen.getByTitle("exact"));

    expect(onOpen).not.toHaveBeenCalled();
  });

  it("does nothing in a row without a link", () => {
    renderTable(items(1));

    fireEvent.click(screen.getByRole("cell", { name: "Item 0" }));

    expect(onOpen).not.toHaveBeenCalled();
  });
});

describe("a table with nothing focusable in its rows", () => {
  it("lets the keyboard into its wrapper, named, so the rows can be scrolled", () => {
    renderTable(items(3), { scrollable: true });
    const region = screen.getByRole("group", { name: "Items, scrollable" });
    expect(region.tabIndex).toBe(0);
    expect(region.contains(screen.getByRole("table"))).toBe(true);
  });

  it("adds no stop to a table whose rows have links", () => {
    renderTable(items(3));
    expect(screen.queryByRole("group")).toBeNull();
    expect((screen.getByRole("table").parentElement as HTMLElement).hasAttribute("tabindex")).toBe(
      false,
    );
  });
});

describe("the padding of the design", () => {
  it("is 4 px 8 px 24 px around the table", () => {
    renderTable(items(1));

    const scroller = screen.getByRole("table").parentElement as HTMLElement;

    expect(scroller.className).toMatch(/\bpx-2 pt-1 pb-6\b/);
  });
});

describe("the sticky head", () => {
  it("leaves room above a focused row, so the head cannot cover it", () => {
    renderTable(items(3));

    const scroller = screen.getByRole("table").parentElement as HTMLElement;

    // The head is 44 px, and the browser aligns the link, which sits 13 px into its row.
    expect(scroller.className).toContain("scroll-pt-15");
  });
});

describe("another list", () => {
  it("starts from the top, and a new page of the same list does not", () => {
    const table = (data: Item[], listKey: string) => (
      <div>
        <DataTable
          label="Items"
          columns={COLUMNS}
          data={data}
          getRowId={(item) => item.id}
          template="1fr"
          minWidth={320}
          listKey={listKey}
        />
      </div>
    );
    const { rerender } = render(table(items(1000), "one"));
    scrollTo(44 * 500);
    const scroller = screen.getByRole("table").parentElement as HTMLElement;

    rerender(table(items(1050), "one"));
    expect(scroller.scrollTop).toBe(44 * 500);

    rerender(table(items(1050), "two"));
    expect(scroller.scrollTop).toBe(0);
  });
});

describe("sorting", () => {
  it("asks for a sort by a column's field", () => {
    const onSort = vi.fn<(field: string) => void>();
    renderTable(items(1), { onSort });

    fireEvent.click(screen.getByRole("button", { name: "Tokens" }));

    expect(onSort).toHaveBeenCalledWith("total_tokens");
  });

  it("says which column is sorted, in words", () => {
    renderTable(items(1), { sort: { field: "name", direction: "asc" }, onSort: () => {} });

    const head = screen.getByRole("columnheader", { name: /Name/ });
    expect(head.getAttribute("aria-sort")).toBe("ascending");
    expect(head.textContent).toBe("Name ↑");
  });

  it("offers no control on a column the server cannot sort", () => {
    renderTable(items(1), { onSort: () => {} });

    expect(screen.queryByRole("button", { name: "Plain" })).toBeNull();
  });
});

describe("loading more", () => {
  it("asks for the next page near the end", () => {
    const onLoadMore = vi.fn<() => void>();
    renderTable(items(20), { hasMore: true, onLoadMore });

    scrollTo(44 * 5);

    expect(onLoadMore).toHaveBeenCalled();
  });

  it("waits for the reader in a tall window, where the end is near without any scrolling", () => {
    const onLoadMore = vi.fn<() => void>();
    removeSize();
    removeSize = giveElementsASize(1000, 1400);
    renderTable(items(50), { hasMore: true, onLoadMore });

    expect(onLoadMore).not.toHaveBeenCalled();

    scrollTo(44);
    expect(onLoadMore).toHaveBeenCalled();
  });

  it("asks at once when the rows do not fill the view, because nothing can scroll", () => {
    const onLoadMore = vi.fn<() => void>();
    renderTable(items(9), { hasMore: true, onLoadMore });

    expect(onLoadMore).toHaveBeenCalled();
  });

  it("does not ask far from the end", () => {
    const onLoadMore = vi.fn<() => void>();
    renderTable(items(1000), { hasMore: true, onLoadMore });

    expect(onLoadMore).not.toHaveBeenCalled();

    scrollTo(44 * 100);
    expect(onLoadMore).not.toHaveBeenCalled();

    scrollTo(44 * 980);
    expect(onLoadMore).toHaveBeenCalled();
  });

  it("does not ask twice while a page is on its way, or when nothing is left", () => {
    const onLoadMore = vi.fn<() => void>();
    renderTable(items(20), { hasMore: true, loadingMore: true, onLoadMore });
    renderTable(items(20), { hasMore: false, onLoadMore });

    expect(onLoadMore).not.toHaveBeenCalled();
  });
});

describe("rowSurface", () => {
  it("uses sel for a selected row", () => {
    expect(rowSurface({ selected: true })).toBe("bg-sel");
  });

  it("uses soft for a selected row with accent text, which sel cannot carry", () => {
    expect(rowSurface({ selected: true, attention: true })).toBe("bg-soft");
  });

  it("only hovers otherwise", () => {
    expect(rowSurface({})).toBe("hover:bg-hover");
    expect(rowSurface({ attention: true })).toBe("hover:bg-hover");
  });

  it("is applied to the row by the table", () => {
    renderTable(items(2), {
      selectedRowId: "item-1",
      rowHasAttention: (item) => item.id === "item-1",
    });

    const row = screen.getByRole("cell", { name: "Item 1" }).parentElement as HTMLElement;
    expect(row.className).toContain("bg-soft");
    expect(row.className).not.toContain("bg-sel");
    expect(row.getAttribute("aria-selected")).toBe("true");
  });
});
