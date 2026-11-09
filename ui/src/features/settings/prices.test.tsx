import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { OTHER_WORKSPACE_ID, WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";
import { formatPerMillion } from "./prices.tsx";

type ModelPrice = components["schemas"]["ModelPrice"];
type ModelPriceCreate = components["schemas"]["ModelPriceCreate"];

const PAGE = `/w/${WORKSPACE_ID}/settings/prices`;

let nextId = 0;

function price(fields: Partial<ModelPrice> = {}): ModelPrice {
  nextId += 1;
  return {
    id: `00000000-0000-4000-8000-${String(nextId).padStart(12, "0")}`,
    workspace_id: WORKSPACE_ID,
    provider: null,
    model_pattern: "^gpt-4o-mini$",
    input_usd_per_million: 0.15,
    output_usd_per_million: 0.6,
    input_price_details: {},
    output_price_details: {},
    valid_from: null,
    priority: 0,
    source: "api",
    created_at: "2026-11-01T00:00:00.000000Z",
    ...fields,
  };
}

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  ...extra,
});

const withPrices = (items: ModelPrice[], extra: FakeRoutes = {}) =>
  routes({ "GET /model-prices": () => ({ items, next_cursor: null }), ...extra });

const openNew = async () => {
  fireEvent.click(await screen.findByRole("button", { name: "New price" }));
  return screen.findByRole("dialog", { name: "New model price" });
};
const type = (scope: HTMLElement, label: string, value: string) =>
  fireEvent.change(within(scope).getByLabelText(label), { target: { value } });
const fillRequired = (dialog: HTMLElement, pattern = "^m$") => {
  type(dialog, "Model pattern", pattern);
  type(dialog, "Input, USD per million tokens", "1.5");
  type(dialog, "Output, USD per million tokens", "2");
};
const submit = (dialog: HTMLElement) =>
  fireEvent.submit(dialog.querySelector("form") as HTMLFormElement);
const rowText = (pattern: string) =>
  screen.getByText(pattern).closest('[role="row"]')?.textContent ?? "";

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  window.sessionStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

/** Slow enough that the page in flight is drawn, as it is over a real network. */
const slowFailure = () =>
  new Promise<ApiFailure>((resolve) =>
    setTimeout(() => resolve(new ApiFailure(500, "internal", "broke")), 20),
  );

describe("formatPerMillion", () => {
  it("writes the exact price without an exponent and never draws null as 0", () => {
    expect(formatPerMillion(0.0000001)).toBe("$0.0000001");
    expect(formatPerMillion(2.5)).toBe("$2.5");
    expect(formatPerMillion(100)).toBe("$100");
    expect(formatPerMillion(0)).toBe("$0");
    expect(formatPerMillion(null)).toBe("-");
    expect(formatPerMillion(undefined)).toBe("-");
  });
});

describe("the list of prices", () => {
  it("shows the loading state until the prices arrive", async () => {
    let answer = (_value: { items: ModelPrice[]; next_cursor: string | null }) => {};
    const gate = new Promise<{ items: ModelPrice[]; next_cursor: string | null }>((resolve) => {
      answer = resolve;
    });
    renderApp(PAGE, routes({ "GET /model-prices": () => gate }));
    expect(await screen.findByText("Loading ...")).toBeDefined();
    await act(async () => answer({ items: [price()], next_cursor: null }));
    expect(await screen.findByRole("table", { name: "Model prices" })).toBeDefined();
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it("says what is missing and the next step when there are none", async () => {
    renderApp(PAGE, withPrices([]));
    expect(await screen.findByText("No model prices yet")).toBeDefined();
    expect(screen.getByText("0 prices")).toBeDefined();
  });

  it("shows an error with its request id in place of the table, and retries", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "broke")
            : { items: [price()], next_cursor: null };
        },
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("req-test")).toBeDefined();
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("table", { name: "Model prices" })).toBeDefined();
  });

  it("hands Try again's focus to New price when the error goes away", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "broke")
            : { items: [price()], next_cursor: null };
        },
      }),
    );
    const again = await within(await screen.findByRole("alert")).findByRole("button", {
      name: "Try again",
    });
    again.focus();
    fireEvent.click(again);
    await screen.findByRole("table", { name: "Model prices" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "New price" }));
  });

  it("hands the stale note's Try again focus to New price", async () => {
    let failNext = true;
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": (request) => {
          if (request.query.get("cursor") === null) {
            return { items: [price({ model_pattern: "first" })], next_cursor: "c2" };
          }
          return failNext
            ? slowFailure()
            : { items: [price({ model_pattern: "second" })], next_cursor: null };
        },
      }),
    );
    await screen.findByText("What is shown may be out of date.");
    failNext = false;
    const again = screen.getByRole("button", { name: "Try again" });
    again.focus();
    fireEvent.click(again);
    await screen.findByText("second");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "New price" }));
  });

  it("keeps rows with a note when a later page fails, and offers Try again", async () => {
    let failNext = true;
    const asked: (string | null)[] = [];
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": (request) => {
          asked.push(request.query.get("cursor"));
          if (request.query.get("cursor") === null) {
            return { items: [price({ model_pattern: "first" })], next_cursor: "c2" };
          }
          return failNext
            ? slowFailure()
            : { items: [price({ model_pattern: "second" })], next_cursor: null };
        },
      }),
    );
    await screen.findByText("first");
    // A table that fits its window loads the next page at once.
    expect(await screen.findByText("What is shown may be out of date.")).toBeDefined();
    expect(screen.getByText("first")).toBeDefined();
    // A next page that fails is not asked for again by itself.
    await act(() => new Promise((resolve) => setTimeout(resolve, 100)));
    expect(asked).toEqual([null, "c2"]);
    failNext = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("second")).toBeDefined();
    expect(asked).toEqual([null, "c2", "c2"]);
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
  });

  it("shows a price's every column, with null as a word and never as 0", async () => {
    renderApp(
      PAGE,
      withPrices([
        price({
          model_pattern: "own",
          provider: "openai",
          input_usd_per_million: 0.15,
          output_usd_per_million: 0.6,
          input_price_details: { cache_read: 0.075 },
          output_price_details: { reasoning: 2 },
          priority: 7,
          valid_from: "2026-10-01T00:00:00.000000Z",
        }),
        price({ model_pattern: "seeded", workspace_id: null, source: "seed" }),
      ]),
    );
    await screen.findByRole("table", { name: "Model prices" });
    const own = rowText("own");
    expect(own).toContain("openai");
    expect(own).toContain("$0.15");
    expect(own).toContain("$0.6");
    expect(own).toContain("in cache_read $0.075, out reasoning $2");
    expect(own).toContain("7");
    expect(own).toContain("2026-10-01");
    expect(own).toContain("this workspace");
    const seeded = rowText("seeded");
    expect(seeded).toContain("every");
    expect(seeded).toContain("global, seed");
    expect(seeded).toContain("-");
  });

  it("shows the whole of a row's cut values in a dialog a keyboard can reach", async () => {
    renderApp(
      PAGE,
      withPrices([
        price({
          model_pattern: "^a-long-pattern-that-does-not-fit-its-column$",
          provider: "openai",
          input_usd_per_million: 123456.123456789,
          input_price_details: { cached: 0.075, audio: 10 },
          output_price_details: { reasoning: 1.5 },
          priority: 7,
          valid_from: "2026-10-01T00:00:00.000000Z",
        }),
      ]),
    );
    fireEvent.click(
      await screen.findByRole("button", {
        name: "View ^a-long-pattern-that-does-not-fit-its-column$",
      }),
    );
    const dialog = await screen.findByRole("dialog", { name: "Model price" });
    const text = dialog.textContent ?? "";
    expect(text).toContain("^a-long-pattern-that-does-not-fit-its-column$");
    expect(text).toContain("openai");
    expect(text).toContain("$123456.123456789");
    expect(text).toContain("cached $0.075");
    expect(text).toContain("audio $10");
    expect(text).toContain("reasoning $1.5");
    expect(text).toContain("7");
    expect(text).toContain("2026-10-01");
    expect(text).toContain("this workspace");
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("puts the whole of a cut price in its cell's tooltip", async () => {
    renderApp(PAGE, withPrices([price({ input_usd_per_million: 123456.123456789 })]));
    await screen.findByRole("table", { name: "Model prices" });
    expect(screen.getByText("$123456.123456789").closest("[title]")?.getAttribute("title")).toBe(
      "$123456.123456789",
    );
  });

  it("holds a table wide enough for its tracks, which scrolls by itself", async () => {
    renderApp(PAGE, withPrices([price()]));
    const table = await screen.findByRole("table", { name: "Model prices" });
    expect(table.getAttribute("style") ?? "").toContain("min-width: 1202px");
    expect(
      gridFloor("minmax(200px, 2fr) 110px 90px 90px minmax(130px, 1fr) 70px 100px 120px 90px 70px"),
    ).toBe(1202);
  });

  it("pages by cursor when the reader scrolls, and keeps the order given", async () => {
    const asked: (string | null)[] = [];
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": (request) => {
          const cursor = request.query.get("cursor");
          asked.push(cursor);
          return cursor === null
            ? {
                items: Array.from({ length: 50 }, (_, index) =>
                  price({ model_pattern: `page-one-${index}` }),
                ),
                next_cursor: "c2",
              }
            : { items: [price({ model_pattern: "page-two" })], next_cursor: null };
        },
      }),
    );
    await screen.findByText("page-one-0");
    expect(screen.getByText("50 prices loaded")).toBeDefined();
    expect(asked).toEqual([null]);
    expect(screen.getByText("More below")).toBeDefined();
    const table = screen.getByRole("table", { name: "Model prices" });
    const scroller = table.parentElement as HTMLElement;
    scroller.scrollTop = 44 * 50;
    fireEvent.scroll(scroller);
    await waitFor(() => expect(asked).toEqual([null, "c2"]));
    await waitFor(() => expect(screen.getByText("51 prices")).toBeDefined());
  });

  it("asks only for a page of the contract's size", async () => {
    const { api } = renderApp(PAGE, withPrices([price()]));
    await screen.findByRole("table", { name: "Model prices" });
    expect(api.requestsTo("GET /model-prices")[0]?.query.get("limit")).toBe("50");
  });

  it("does not show one workspace's prices in another", async () => {
    const { router } = renderApp(
      PAGE,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
        "GET /model-prices": (request) => ({
          items: [
            price({
              model_pattern:
                request.headers.get("x-workspace-id") === WORKSPACE_ID ? "mine" : "theirs",
            }),
          ],
          next_cursor: null,
        }),
      }),
    );
    await screen.findByText("mine");
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/settings/prices",
        params: { workspaceId: OTHER_WORKSPACE_ID },
      }),
    );
    expect(await screen.findByText("theirs")).toBeDefined();
    expect(screen.queryByText("mine")).toBeNull();
  });
});

describe("adding a price", () => {
  it("says a row applies only from now on and is never changed", async () => {
    renderApp(PAGE, withPrices([]));
    const dialog = await openNew();
    expect(within(dialog).getByText(/A row is never changed or removed/)).toBeDefined();
    expect(within(dialog).getByText(/events received from now on/)).toBeDefined();
  });

  it("reads the warning with the dialog and the hint with the pattern", async () => {
    renderApp(PAGE, withPrices([]));
    const dialog = await openNew();
    const warning = document.getElementById(dialog.getAttribute("aria-describedby") ?? "");
    expect(warning?.textContent).toMatch(/A row is never changed or removed/);
    const pattern = within(dialog).getByLabelText("Model pattern");
    const hint = document.getElementById(pattern.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toMatch(/A regular expression searched/);
  });

  it("sends only what was filled in", async () => {
    const seen: ModelPriceCreate[] = [];
    renderApp(
      PAGE,
      withPrices([], {
        "POST /model-prices": (request) => {
          seen.push(request.body as ModelPriceCreate);
          return price({ model_pattern: "^m$" });
        },
      }),
    );
    const dialog = await openNew();
    fillRequired(dialog);
    submit(dialog);
    expect(await screen.findByText(/Price for \^m\$ added/)).toBeDefined();
    expect(seen).toEqual([
      {
        model_pattern: "^m$",
        input_usd_per_million: 1.5,
        output_usd_per_million: 2,
        priority: 0,
      },
    ]);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("keeps the count beside the note after adding, so a page's count is still heard", async () => {
    let items = [price()];
    renderApp(
      PAGE,
      routes({
        "GET /model-prices": () => ({ items, next_cursor: null }),
        "POST /model-prices": () => {
          const created = price({ model_pattern: "^m$" });
          items = [created, ...items];
          return created;
        },
      }),
    );
    await screen.findByText("1 price");
    const dialog = await openNew();
    fillRequired(dialog);
    submit(dialog);
    expect(await screen.findByText(/Price for \^m\$ added/)).toBeDefined();
    expect(await screen.findByText("2 prices")).toBeDefined();
  });

  it("sends everything filled in, and shows the new row", async () => {
    const seen: ModelPriceCreate[] = [];
    let items: ModelPrice[] = [];
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /model-prices": () => ({ items, next_cursor: null }),
        "POST /model-prices": (request) => {
          seen.push(request.body as ModelPriceCreate);
          const created = price({ model_pattern: "^full$" });
          items = [created];
          return created;
        },
      }),
    );
    const dialog = await openNew();
    fillRequired(dialog, "^full$");
    type(dialog, "Provider (optional, empty means every provider)", "openai");
    type(dialog, "Valid from, runs started that day UTC or later (optional)", "2026-10-01");
    type(dialog, "Priority (optional, highest wins)", "-5");
    fireEvent.click(
      within(dialog).getAllByRole("button", { name: "Add token type" })[0] as HTMLElement,
    );
    type(dialog, "Input token types (optional): row 1 token type", "cache_read");
    type(dialog, "Input token types (optional): row 1 USD per million", "0.075");
    fireEvent.click(
      within(dialog).getAllByRole("button", { name: "Add token type" })[1] as HTMLElement,
    );
    type(dialog, "Output token types (optional): row 1 token type", "reasoning");
    type(dialog, "Output token types (optional): row 1 USD per million", "3");
    submit(dialog);
    expect(await screen.findByText("^full$")).toBeDefined();
    expect(seen).toEqual([
      {
        provider: "openai",
        model_pattern: "^full$",
        input_usd_per_million: 1.5,
        output_usd_per_million: 2,
        input_price_details: { cache_read: 0.075 },
        output_price_details: { reasoning: 3 },
        valid_from: "2026-10-01T00:00:00.000000Z",
        priority: -5,
      },
    ]);
    expect(api.requestsTo("GET /model-prices").length).toBeGreaterThan(1);
  });

  it("sends nothing when a required field is missing, and says which", async () => {
    const { api } = renderApp(PAGE, withPrices([]));
    const dialog = await openNew();
    submit(dialog);
    expect(await within(dialog).findByText("Enter the model pattern.")).toBeDefined();
    expect(within(dialog).getByText("Enter a price for input tokens.")).toBeDefined();
    expect(within(dialog).getByText("Enter a price for output tokens.")).toBeDefined();
    expect(api.requestsTo("POST /model-prices")).toEqual([]);
  });

  it("refuses a token type with no price, and two rows of the same type", async () => {
    const { api } = renderApp(PAGE, withPrices([]));
    const dialog = await openNew();
    fillRequired(dialog);
    fireEvent.click(
      within(dialog).getAllByRole("button", { name: "Add token type" })[0] as HTMLElement,
    );
    type(dialog, "Input token types (optional): row 1 token type", "cache_read");
    submit(dialog);
    expect(
      await within(dialog).findByText(
        "Give every token type a name and a price, or remove the row.",
      ),
    ).toBeDefined();
    type(dialog, "Input token types (optional): row 1 USD per million", "1");
    fireEvent.click(
      within(dialog).getAllByRole("button", { name: "Add token type" })[0] as HTMLElement,
    );
    type(dialog, "Input token types (optional): row 2 token type", "cache_read");
    type(dialog, "Input token types (optional): row 2 USD per million", "2");
    submit(dialog);
    expect(await within(dialog).findByText("Two rows name cache_read. Keep one.")).toBeDefined();
    expect(api.requestsTo("POST /model-prices")).toEqual([]);
  });

  it("removes a token type and hands focus to the button that stays", async () => {
    renderApp(PAGE, withPrices([]));
    const dialog = await openNew();
    const add = within(dialog).getAllByRole("button", { name: "Add token type" })[0] as HTMLElement;
    fireEvent.click(add);
    fireEvent.click(
      within(dialog).getByRole("button", { name: "Remove Input token types (optional) row 1" }),
    );
    expect(document.activeElement).toBe(add);
  });

  it("adds one row for a double Enter, since rows are never removed", async () => {
    let answer = (_value: ModelPrice) => {};
    const slow = new Promise<ModelPrice>((resolve) => {
      answer = resolve;
    });
    const { api } = renderApp(PAGE, withPrices([], { "POST /model-prices": () => slow }));
    const dialog = await openNew();
    fillRequired(dialog);
    submit(dialog);
    submit(dialog);
    await act(async () => answer(price()));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("POST /model-prices")).toHaveLength(1);
  });

  it("marks the field a 400 names and takes focus to it", async () => {
    renderApp(
      PAGE,
      withPrices([], {
        "POST /model-prices": () =>
          new ApiFailure(400, "invalid", "must be a regular expression", {
            details: { field: "model_pattern" },
          }),
      }),
    );
    const dialog = await openNew();
    fillRequired(dialog, "(");
    submit(dialog);
    expect(await within(dialog).findByText("must be a regular expression")).toBeDefined();
    const field = within(dialog).getByLabelText("Model pattern");
    expect(field.getAttribute("aria-invalid")).toBe("true");
    await waitFor(() => expect(document.activeElement).toBe(field));
  });

  it("says the workspace has its 500 rows on a 409, keeps the form, and reads the list", async () => {
    const { api } = renderApp(
      PAGE,
      withPrices([], {
        "POST /model-prices": () =>
          new ApiFailure(409, "conflict", "the workspace has 500 rows already"),
      }),
    );
    const dialog = await openNew();
    fillRequired(dialog, "keep-me");
    submit(dialog);
    expect(await within(dialog).findByText(/already has its 500 price rows/)).toBeDefined();
    expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
    expect((within(dialog).getByLabelText("Model pattern") as HTMLInputElement).value).toBe(
      "keep-me",
    );
    await waitFor(() => expect(api.requestsTo("GET /model-prices").length).toBeGreaterThan(1));
  });

  it("never retries a failed add on its own, and offers Try again", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      withPrices([], {
        "POST /model-prices": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broke") : price();
        },
      }),
    );
    const dialog = await openNew();
    fillRequired(dialog);
    submit(dialog);
    const retry = await within(dialog).findByRole("button", { name: "Try again" });
    expect(calls).toBe(1);
    fireEvent.click(retry);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(calls).toBe(2);
  });
});
