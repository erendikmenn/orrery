import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { OTHER_WORKSPACE_ID, WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type FeedbackConfig = components["schemas"]["FeedbackConfig"];
type FeedbackConfigWrite = components["schemas"]["FeedbackConfigWrite"];

const PAGE = `/w/${WORKSPACE_ID}/settings/feedback-keys`;

function config(fields: Partial<FeedbackConfig> = {}): FeedbackConfig {
  return {
    feedback_key: "correctness",
    config: { type: "continuous", min: 0, max: 1 },
    is_lower_score_better: false,
    created_at: "2026-11-01T00:00:00.000000Z",
    modified_at: "2026-11-02T00:00:00.000000Z",
    ...fields,
  };
}

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  ...extra,
});

const withKeys = (items: FeedbackConfig[], extra: FakeRoutes = {}) =>
  routes({ "GET /feedback-configs": () => ({ items }), ...extra });

const openNew = async () => {
  const button = await screen.findByRole("button", { name: "New feedback key" });
  await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("false"));
  fireEvent.click(button);
  return screen.findByRole("dialog", { name: "New feedback key" });
};
const type = (scope: HTMLElement, label: string, value: string) =>
  fireEvent.change(within(scope).getByLabelText(label), { target: { value } });
const submit = (dialog: HTMLElement) =>
  fireEvent.submit(dialog.querySelector("form") as HTMLFormElement);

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

describe("the list of feedback keys", () => {
  it("shows the loading state until the keys arrive", async () => {
    let answer = (_value: { items: FeedbackConfig[] }) => {};
    const gate = new Promise<{ items: FeedbackConfig[] }>((resolve) => {
      answer = resolve;
    });
    renderApp(PAGE, routes({ "GET /feedback-configs": () => gate }));
    expect(await screen.findByText("Loading ...")).toBeDefined();
    await act(async () => answer({ items: [config()] }));
    expect(await screen.findByRole("table", { name: "Feedback keys" })).toBeDefined();
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it("says what a key is when there are none", async () => {
    renderApp(PAGE, withKeys([]));
    expect(await screen.findByText("No feedback keys yet")).toBeDefined();
    expect(screen.getByText(/A key names one kind of score/)).toBeDefined();
    expect(screen.getByText("0 keys")).toBeDefined();
  });

  it("shows an error with its request id in place of the table, and retries", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "something broke")
            : { items: [config()] };
        },
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("Something went wrong in orrery")).toBeDefined();
    expect(within(alert).getByText("req-test")).toBeDefined();
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("table", { name: "Feedback keys" })).toBeDefined();
  });

  it("hands Try again's focus to New feedback key when the error goes away", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broke") : { items: [config()] };
        },
      }),
    );
    const again = within(await screen.findByRole("alert")).getByRole("button", {
      name: "Try again",
    });
    again.focus();
    fireEvent.click(again);
    await screen.findByRole("table", { name: "Feedback keys" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "New feedback key" }));
  });

  it("hands the stale note's Try again focus to New feedback key", async () => {
    let fail = false;
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () =>
          fail ? new ApiFailure(500, "internal", "broke") : { items: [config()] },
      }),
    );
    await screen.findByRole("table", { name: "Feedback keys" });
    fail = true;
    await act(() => queryClient.refetchQueries());
    await screen.findByText("What is shown may be out of date.");
    fail = false;
    const again = screen.getByRole("button", { name: "Try again" });
    again.focus();
    fireEvent.click(again);
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "New feedback key" }));
  });

  it("keeps rows on screen with a note when a later read fails", async () => {
    let fail = false;
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () =>
          fail ? new ApiFailure(500, "internal", "broke") : { items: [config()] },
      }),
    );
    await screen.findByRole("table", { name: "Feedback keys" });
    fail = true;
    await act(() => queryClient.refetchQueries());
    expect(await screen.findByText("What is shown may be out of date.")).toBeDefined();
    expect(screen.getByRole("table", { name: "Feedback keys" })).toBeDefined();
  });

  it("shows each type's scale in words", async () => {
    renderApp(
      PAGE,
      withKeys([
        config({ feedback_key: "bounded" }),
        config({ feedback_key: "open", config: { type: "continuous" } }),
        config({ feedback_key: "lower-bound", config: { type: "continuous", min: 2 } }),
        config({ feedback_key: "upper-bound", config: { type: "continuous", max: 9 } }),
        config({
          feedback_key: "points",
          config: {
            type: "continuous",
            min: 0,
            max: 2,
            categories: [
              { value: 0, label: "no" },
              { value: 2, label: "yes" },
            ],
          },
        }),
        config({
          feedback_key: "vote",
          config: {
            type: "categorical",
            categories: [{ value: 0 }, { value: 1 }, { value: 2 }],
          },
          is_lower_score_better: true,
        }),
        config({ feedback_key: "note", config: { type: "freeform" } }),
      ]),
    );
    await screen.findByRole("table", { name: "Feedback keys" });
    const rowText = (name: string) =>
      screen.getByText(name).closest('[role="row"]')?.textContent ?? "";
    expect(rowText("bounded")).toContain("0 to 1");
    expect(rowText("open")).toContain("any number");
    expect(rowText("lower-bound")).toContain("from 2");
    expect(rowText("upper-bound")).toContain("up to 9");
    expect(rowText("points")).toContain("0 to 2, 2 labelled");
    expect(rowText("vote")).toContain("3 categories");
    expect(rowText("vote")).toContain("yes");
    expect(rowText("note")).toContain("freeform");
    expect(rowText("note")).toContain("-");
    expect(screen.getByText("7 keys")).toBeDefined();
  });

  it("keeps only the rows in view in the document for a long list", async () => {
    const many = Array.from({ length: 1000 }, (_, index) =>
      config({ feedback_key: `key-${index}` }),
    );
    renderApp(PAGE, withKeys(many));
    await screen.findByRole("table", { name: "Feedback keys" });
    expect(screen.getByText("key-0")).toBeDefined();
    expect(screen.queryByText("key-999")).toBeNull();
    expect(screen.getByText("1000 keys")).toBeDefined();
  });

  it("holds a table wide enough for its tracks, which scrolls by itself", async () => {
    renderApp(PAGE, withKeys([config()]));
    const table = await screen.findByRole("table", { name: "Feedback keys" });
    const style = table.getAttribute("style") ?? "";
    expect(style).toContain("min-width: 864px");
    expect(gridFloor("minmax(180px, 2fr) 100px minmax(160px, 1fr) 110px 100px 130px")).toBe(864);
  });

  it("uses the same word for one key as a heading says", async () => {
    renderApp(PAGE, withKeys([config()]));
    expect(await screen.findByText("1 key")).toBeDefined();
    expect(screen.getByRole("heading", { name: "Feedback keys", level: 1 })).toBeDefined();
  });

  it("keeps the count beside a saved key's note, so a change of it is heard", async () => {
    let items = [config(), config({ feedback_key: "tone" })];
    renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => ({ items }),
        "PUT /feedback-configs/{feedback_key}": () => {
          items = [...items, config({ feedback_key: "fresh" })];
          return config({ feedback_key: "fresh" });
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "fresh");
    submit(dialog);
    expect(await screen.findByText("Key fresh added.")).toBeDefined();
    expect(await screen.findByText("3 keys")).toBeDefined();
  });

  it("does not show one workspace's keys in another", async () => {
    const { router } = renderApp(
      PAGE,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
        "GET /feedback-configs": (request) =>
          request.headers.get("x-workspace-id") === WORKSPACE_ID
            ? { items: [config({ feedback_key: "mine" })] }
            : { items: [config({ feedback_key: "theirs" })] },
      }),
    );
    await screen.findByText("mine");
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/settings/feedback-keys",
        params: { workspaceId: OTHER_WORKSPACE_ID },
      }),
    );
    expect(await screen.findByText("theirs")).toBeDefined();
    expect(screen.queryByText("mine")).toBeNull();
  });
});

describe("adding a key", () => {
  it("reads what a config does with the dialog", async () => {
    renderApp(PAGE, withKeys([]));
    const dialog = await openNew();
    const warning = document.getElementById(dialog.getAttribute("aria-describedby") ?? "");
    expect(warning?.textContent).toMatch(/New feedback on this key must fit this config/);
  });

  it("sends a continuous config with its bounds and encodes the key in the path", async () => {
    const seen: FeedbackConfigWrite[] = [];
    const { api } = renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config({ feedback_key: "a/b c" });
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "a/b c");
    type(dialog, "Lowest score (optional)", "-1");
    type(dialog, "Highest score (optional)", "1.5");
    fireEvent.click(within(dialog).getByRole("button", { name: "Lower score is better" }));
    submit(dialog);
    expect(await screen.findByText("Key a/b c added.")).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")[0]?.path).toBe(
      "/feedback-configs/a%2Fb%20c",
    );
    expect(seen).toEqual([
      {
        config: { type: "continuous", min: -1, max: 1.5 },
        is_lower_score_better: true,
      },
    ]);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("sends a continuous config with no bounds as just its type", async () => {
    const seen: FeedbackConfigWrite[] = [];
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config();
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "score");
    submit(dialog);
    await screen.findByText("Key score added.");
    expect(seen).toEqual([{ config: { type: "continuous" }, is_lower_score_better: false }]);
  });

  it("sends labelled points with a continuous key, and skips a row left blank", async () => {
    const seen: FeedbackConfigWrite[] = [];
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config();
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "with-points");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "0");
    type(dialog, "Row 1 label (optional)", "none");
    type(dialog, "Row 3 value", "1");
    submit(dialog);
    await screen.findByText("Key with-points added.");
    expect(seen[0]?.config).toEqual({
      type: "continuous",
      categories: [{ value: 0, label: "none" }, { value: 1 }],
    });
  });

  it("sends a categorical config with its categories and no bounds", async () => {
    const seen: FeedbackConfigWrite[] = [];
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config();
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "vote");
    type(dialog, "Type", "categorical");
    expect(within(dialog).queryByLabelText("Lowest score (optional)")).toBeNull();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "0");
    type(dialog, "Row 1 label (optional)", "no");
    type(dialog, "Row 2 value", "1");
    type(dialog, "Row 2 label (optional)", "yes");
    submit(dialog);
    await screen.findByText("Key vote added.");
    expect(seen[0]?.config).toEqual({
      type: "categorical",
      categories: [
        { value: 0, label: "no" },
        { value: 1, label: "yes" },
      ],
    });
  });

  it("keeps two added rows apart when the list refreshes between them", async () => {
    let keys = [config()];
    const { queryClient } = renderApp(
      PAGE,
      routes({ "GET /feedback-configs": () => ({ items: keys }) }),
    );
    const dialog = await openNew();
    type(dialog, "Type", "categorical");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    keys = [config(), config({ feedback_key: "newer" })];
    await act(() => queryClient.invalidateQueries());
    await screen.findByText("newer");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "0");
    type(dialog, "Row 2 value", "1");
    expect(within(dialog).getByLabelText("Row 1 value")).toHaveProperty("value", "0");
    expect(within(dialog).getByLabelText("Row 2 value")).toHaveProperty("value", "1");
  });

  it("sends a freeform config with no bounds or rows", async () => {
    const seen: FeedbackConfigWrite[] = [];
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config();
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "note");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "3");
    type(dialog, "Type", "freeform");
    submit(dialog);
    await screen.findByText("Key note added.");
    expect(seen[0]).toEqual({ config: { type: "freeform" }, is_lower_score_better: false });
  });

  it("removes a row, and hands focus to the button that stays", async () => {
    renderApp(PAGE, withKeys([]));
    const dialog = await openNew();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove row 1" }));
    expect(within(dialog).queryByLabelText("Row 1 value")).toBeNull();
    expect(document.activeElement?.textContent).toBe("Add row");
  });

  it("refuses a categorical key with fewer than two categories", async () => {
    const { api } = renderApp(PAGE, withKeys([]));
    const dialog = await openNew();
    type(dialog, "Key", "vote");
    type(dialog, "Type", "categorical");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "0");
    submit(dialog);
    expect(await within(dialog).findByRole("alert")).toBeDefined();
    expect(
      within(dialog).getByText("A categorical key needs at least two categories."),
    ).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
  });

  it("refuses a row with a label but no number", async () => {
    const { api } = renderApp(PAGE, withKeys([]));
    const dialog = await openNew();
    type(dialog, "Key", "k");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 label (optional)", "floating");
    submit(dialog);
    expect(
      await within(dialog).findByText("Give every row a number, or remove the row."),
    ).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
  });

  it("refuses a key of only spaces without asking the server", async () => {
    const { api } = renderApp(PAGE, withKeys([]));
    const dialog = await openNew();
    type(dialog, "Key", "   ");
    submit(dialog);
    expect(await within(dialog).findByText("Enter a key.")).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
  });

  it("never replaces a key that exists through New", async () => {
    const { api } = renderApp(PAGE, withKeys([config()]));
    const dialog = await openNew();
    type(dialog, "Key", "correctness");
    submit(dialog);
    expect(
      await within(dialog).findByText(
        "The key correctness already has a config. Edit it in the list.",
      ),
    ).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
  });

  it("keeps New unavailable while the list is on its way, so a key cannot be replaced", async () => {
    let answer = (_value: { items: FeedbackConfig[] }) => {};
    const gate = new Promise<{ items: FeedbackConfig[] }>((resolve) => {
      answer = resolve;
    });
    const { api } = renderApp(PAGE, routes({ "GET /feedback-configs": () => gate }));
    const button = await screen.findByRole("button", { name: "New feedback key" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button);
    expect(screen.queryByRole("dialog")).toBeNull();
    await act(async () => answer({ items: [config()] }));
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("false"));
    fireEvent.click(button);
    const dialog = await screen.findByRole("dialog", { name: "New feedback key" });
    type(dialog, "Key", "correctness");
    submit(dialog);
    expect(await within(dialog).findByText(/already has a config/)).toBeDefined();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
  });

  it("keeps New unavailable when the list failed, until a read has worked", async () => {
    let calls = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broke") : { items: [config()] };
        },
      }),
    );
    const alert = await screen.findByRole("alert");
    const button = screen.getByRole("button", { name: "New feedback key" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toEqual([]);
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBe("false"));
  });

  it("saves once for a double Enter", async () => {
    let answer = (_value: FeedbackConfig) => {};
    const slow = new Promise<FeedbackConfig>((resolve) => {
      answer = resolve;
    });
    const { api } = renderApp(
      PAGE,
      withKeys([], { "PUT /feedback-configs/{feedback_key}": () => slow }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "fresh");
    submit(dialog);
    submit(dialog);
    await act(async () => answer(config({ feedback_key: "fresh" })));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("PUT /feedback-configs/{feedback_key}")).toHaveLength(1);
  });

  it("marks the field a 400 names, and keeps what was typed", async () => {
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": () =>
          new ApiFailure(400, "invalid", "must be less than max", {
            details: { field: "config.min" },
          }),
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "scored");
    type(dialog, "Lowest score (optional)", "5");
    type(dialog, "Highest score (optional)", "1");
    submit(dialog);
    expect(await within(dialog).findByText("must be less than max")).toBeDefined();
    expect(
      within(dialog).getByLabelText("Lowest score (optional)").getAttribute("aria-invalid"),
    ).toBe("true");
    expect((within(dialog).getByLabelText("Key") as HTMLInputElement).value).toBe("scored");
    await waitFor(() =>
      expect(document.activeElement).toBe(within(dialog).getByLabelText("Lowest score (optional)")),
    );
  });

  it("marks the rows when the server refuses the categories", async () => {
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": () =>
          new ApiFailure(400, "invalid", "values must lie within min and max", {
            details: { field: "config.categories" },
          }),
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "scored");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add row" }));
    type(dialog, "Row 1 value", "9");
    submit(dialog);
    expect(await within(dialog).findByText("values must lie within min and max")).toBeDefined();
  });

  it("shows the whole message when a nested field cannot be marked, and offers no retry", async () => {
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": () =>
          new ApiFailure(400, "invalid", "labels must be distinct", {
            details: { field: "config.categories[1].label" },
          }),
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "scored");
    submit(dialog);
    expect(await within(dialog).findByText("labels must be distinct")).toBeDefined();
    expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("never retries a failed save on its own, and offers Try again", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      withKeys([], {
        "PUT /feedback-configs/{feedback_key}": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "broke")
            : config({ feedback_key: "retried" });
        },
      }),
    );
    const dialog = await openNew();
    type(dialog, "Key", "retried");
    submit(dialog);
    const retry = await within(dialog).findByRole("button", { name: "Try again" });
    expect(calls).toBe(1);
    fireEvent.click(retry);
    expect(await screen.findByText("Key retried added.")).toBeDefined();
    expect(calls).toBe(2);
  });
});

describe("editing a key", () => {
  it("fills the form from the row and replaces the whole config", async () => {
    const seen: { path: string; body: FeedbackConfigWrite }[] = [];
    renderApp(
      PAGE,
      withKeys(
        [
          config({
            feedback_key: "vote",
            config: {
              type: "categorical",
              categories: [
                { value: 0, label: "no" },
                { value: 1, label: "yes" },
              ],
            },
            is_lower_score_better: true,
          }),
        ],
        {
          "PUT /feedback-configs/{feedback_key}": (request) => {
            seen.push({ path: request.path, body: request.body as FeedbackConfigWrite });
            return config({ feedback_key: "vote" });
          },
        },
      ),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit vote" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit vote" });
    expect((within(dialog).getByLabelText("Type") as HTMLSelectElement).value).toBe("categorical");
    expect(
      (within(dialog).getByLabelText("Row 2 label (optional)") as HTMLInputElement).value,
    ).toBe("yes");
    expect(
      within(dialog)
        .getByRole("button", { name: "Lower score is better" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    expect(within(dialog).queryByLabelText("Key")).toBeNull();
    type(dialog, "Row 2 label (optional)", "maybe");
    submit(dialog);
    await screen.findByText("Key vote saved.");
    expect(seen).toEqual([
      {
        path: "/feedback-configs/vote",
        body: {
          config: {
            type: "categorical",
            categories: [
              { value: 0, label: "no" },
              { value: 1, label: "maybe" },
            ],
          },
          is_lower_score_better: true,
        },
      },
    ]);
  });

  it("keeps a bound of 0 when the key is saved again", async () => {
    const seen: FeedbackConfigWrite[] = [];
    renderApp(
      PAGE,
      withKeys([config()], {
        "PUT /feedback-configs/{feedback_key}": (request) => {
          seen.push(request.body as FeedbackConfigWrite);
          return config();
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit correctness" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit correctness" });
    submit(dialog);
    await screen.findByText("Key correctness saved.");
    expect(seen[0]?.config).toEqual({ type: "continuous", min: 0, max: 1 });
  });

  it("reads a freeform config whose categories are null without breaking", async () => {
    renderApp(
      PAGE,
      withKeys([
        config({
          feedback_key: "note",
          // The server sends null here, where the contract has an optional list.
          config: { type: "freeform", categories: null as unknown as undefined },
        }),
      ]),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit note" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit note" });
    expect((within(dialog).getByLabelText("Type") as HTMLSelectElement).value).toBe("freeform");
  });

  it("closes on Escape while nothing is running", async () => {
    renderApp(PAGE, withKeys([config()]));
    fireEvent.click(await screen.findByRole("button", { name: "Edit correctness" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit correctness" });
    act(() => (dialog as HTMLDialogElement).close());
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

describe("deleting a key", () => {
  const askDelete = async (key = "correctness") => {
    fireEvent.click(await screen.findByRole("button", { name: `Delete ${key}` }));
    return screen.findByRole("dialog", { name: "Delete this key?" });
  };

  it("asks first, then deletes and says so", async () => {
    let items = [config()];
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => ({ items }),
        "DELETE /feedback-configs/{feedback_key}": () => {
          items = [];
          return undefined;
        },
      }),
    );
    const dialog = await askDelete();
    expect(within(dialog).getByText("correctness")).toBeDefined();
    within(dialog).getByRole("button", { name: "Delete key" }).focus();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete key" }));
    expect(await screen.findByText("Key correctness deleted.")).toBeDefined();
    expect(api.requestsTo("DELETE /feedback-configs/{feedback_key}")[0]?.path).toBe(
      "/feedback-configs/correctness",
    );
    expect(await screen.findByText("No feedback keys yet")).toBeDefined();
    await waitFor(() => expect(document.activeElement?.textContent).toBe("New feedback key"));
  });

  it("says a rubric uses the key on a 409, and keeps the row", async () => {
    renderApp(
      PAGE,
      withKeys([config()], {
        "DELETE /feedback-configs/{feedback_key}": () =>
          new ApiFailure(409, "conflict", "an annotation queue's rubric uses the feedback config"),
      }),
    );
    const dialog = await askDelete();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete key" }));
    expect(await within(dialog).findByText(/A review queue's rubric uses this key/)).toBeDefined();
    expect(within(dialog).getByText("That conflicts with the current state")).toBeDefined();
    expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
    expect(screen.getByRole("button", { name: "Delete correctness" })).toBeDefined();
  });

  it("reads the list again when a delete is refused", async () => {
    const { api } = renderApp(
      PAGE,
      withKeys([config()], {
        "DELETE /feedback-configs/{feedback_key}": () =>
          new ApiFailure(409, "conflict", "an annotation queue's rubric uses the feedback config"),
      }),
    );
    const dialog = await askDelete();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete key" }));
    await within(dialog).findByText(/A review queue's rubric uses this key/);
    await waitFor(() => expect(api.requestsTo("GET /feedback-configs")).toHaveLength(2));
  });

  it("drops an old refusal when the dialog is opened again", async () => {
    renderApp(
      PAGE,
      withKeys([config()], {
        "DELETE /feedback-configs/{feedback_key}": () =>
          new ApiFailure(409, "conflict", "an annotation queue's rubric uses the feedback config"),
      }),
    );
    const dialog = await askDelete();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete key" }));
    await within(dialog).findByText(/A review queue's rubric uses this key/);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const again = await askDelete();
    expect(within(again).queryByText(/A review queue's rubric uses this key/)).toBeNull();
  });

  it("keeps a failure of the server apart from the 409", async () => {
    renderApp(
      PAGE,
      withKeys([config()], {
        "DELETE /feedback-configs/{feedback_key}": () => new ApiFailure(500, "internal", "broke"),
      }),
    );
    const dialog = await askDelete();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete key" }));
    expect(await within(dialog).findByText("Something went wrong in orrery")).toBeDefined();
    expect(within(dialog).queryByText(/rubric uses this key/)).toBeNull();
    expect(within(dialog).getByRole("button", { name: "Try again" })).toBeDefined();
  });
});
