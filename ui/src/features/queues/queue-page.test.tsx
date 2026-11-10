import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import {
  ITEM_ID,
  OTHER_ITEM_ID,
  QUEUE_ID,
  RUN_ID,
  TRACE_ID,
  feedbackConfig,
  queue,
  rubricItem,
  runDetail,
  runItem,
  threadItem,
} from "../../test/queue-fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/queues/${QUEUE_ID}`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /datasets": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({
      items: [feedbackConfig("quality", { type: "continuous", min: 0, max: 1 })],
    }),
    "GET /annotation-queues/{queue_id}": () => queue(),
    "GET /annotation-queues/{queue_id}/items": () => ({ items: [], next_cursor: null }),
    "GET /runs/{run_id}": () => runDetail(),
    ...extra,
  }) satisfies FakeRoutes;

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("a review queue's page", () => {
  it("shows the counts, reservation, rubric and a way to start", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({
            reservation_seconds: 300,
            rubric_instructions: "Score honestly.",
            rubric_items: [rubricItem({ feedback_key: "quality", is_required: true })],
          }),
      }),
    );
    await screen.findByRole("heading", { name: "support answers" });
    expect(screen.getByText("300 s")).toBeTruthy();
    expect(screen.getByText("Score honestly.")).toBeTruthy();
    const rubric = screen.getByRole("region", { name: "Rubric" });
    await within(rubric).findByText("continuous, required");
    expect(screen.getByRole("link", { name: "Start reviewing" }).getAttribute("href")).toBe(
      `${PAGE}/review`,
    );
  });

  it("breaks a long rubric key and description instead of scrolling the page", async () => {
    const key = "k".repeat(200);
    const description = "d".repeat(460);
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({ rubric_items: [rubricItem({ feedback_key: key, description })] }),
      }),
    );
    const rubric = await screen.findByRole("region", { name: "Rubric" });
    const keyText = await within(rubric).findByText(key);
    expect(keyText.parentElement?.className).toContain("wrap-anywhere");
    expect(within(rubric).getByText(description).className).toContain("wrap-anywhere");
  });

  it("names a run by reading it, and a thread by its id, and links each to its feedback", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [
            runItem({
              reviewed_by: "ada",
              status: "completed",
              reviewed_at: "2026-11-02T00:00:00Z",
            }),
            threadItem({ id: OTHER_ITEM_ID }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const run = await screen.findByRole("link", { name: "answer the customer" });
    const href = run.getAttribute("href") ?? "";
    expect(href).toContain(`/traces/${TRACE_ID}`);
    expect(href).toContain(RUN_ID);
    const thread = screen.getByRole("link", { name: "support-thread-1" });
    expect(thread.getAttribute("href")).toContain("/threads/support-thread-1");
    expect(within(thread).getByText("support-thread-1").className).toContain("font-mono");
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(1);
    expect(api.requestsTo("GET /runs/{run_id}")[0]?.query.get("trace_id")).toBe(TRACE_ID);
    const row = screen.getByRole("row", { name: /answer the customer/ });
    expect(within(row).getByText("completed")).toBeTruthy();
    expect(within(row).getByText("ada")).toBeTruthy();
  });

  it("keeps a run's id when its name cannot be read", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [runItem()],
          next_cursor: null,
        }),
        "GET /runs/{run_id}": () => new ApiFailure(404, "not_found", "gone"),
      }),
    );
    const link = await screen.findByRole("link", { name: RUN_ID });
    expect(within(link).getByText(RUN_ID).className).toContain("font-mono");
  });

  it("shows who holds a reservation and until when, in plain time", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [runItem({ reserved_by: "grace", reserved_until: "2099-01-01T10:11:12Z" })],
          next_cursor: null,
        }),
      }),
    );
    const row = await screen.findByRole("row", { name: /answer the customer/ });
    const cell = within(row).getByText(/^grace until/);
    const text = cell.textContent ?? "";
    expect(text).toMatch(/\d{2}:\d{2}:\d{2}/);
    expect(cell.getAttribute("title")).toBe(text);
  });

  it("shows no holder once a reservation has ended", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [runItem({ reserved_by: "grace", reserved_until: "2020-01-01T10:11:12Z" })],
          next_cursor: null,
        }),
      }),
    );
    const row = await screen.findByRole("row", { name: /answer the customer/ });
    expect(within(row).queryByText(/grace/)).toBeNull();
  });

  it("explains how to add items when a queue has none", async () => {
    renderApp(PAGE, routes());
    await screen.findByText("No items yet");
    expect(screen.getByText(/Add runs from Traces/)).toBeTruthy();
  });

  it("offers no add form here: items come from Traces and Threads", async () => {
    renderApp(PAGE, routes());
    await screen.findByText("No items yet");
    expect(screen.queryByRole("button", { name: /add/i })).toBeNull();
  });

  it("filters by status through the URL", async () => {
    const { api, router } = renderApp(
      `${PAGE}?status=skipped`,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({ items: [], next_cursor: null }),
      }),
    );
    await screen.findByText("No skipped items");
    expect(api.requestsTo("GET /annotation-queues/{queue_id}/items")[0]?.query.get("status")).toBe(
      "skipped",
    );
    fireEvent.change(screen.getByLabelText("Status"), { target: { value: "" } });
    await screen.findByText("No items yet");
    expect(router.state.location.search).toEqual({});
  });

  it("offers Clear filters when a filter matches nothing, and hands focus to Status", async () => {
    const { router } = renderApp(`${PAGE}?status=skipped`, routes());
    await screen.findByText("No skipped items");
    const clear = screen.getByRole("button", { name: "Clear filters" });
    clear.focus();
    fireEvent.click(clear);
    await screen.findByText("No items yet");
    expect(router.state.location.search).toEqual({});
    expect(document.activeElement).toBe(screen.getByLabelText("Status"));
  });

  it("keeps the rows on screen while a changed filter is read", async () => {
    let release: (() => void) | undefined;
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": (request) =>
          request.query.get("status") === "completed"
            ? new Promise((resolve) => {
                release = () => resolve({ items: [], next_cursor: null });
              })
            : { items: [runItem()], next_cursor: null },
      }),
    );
    await screen.findByRole("link", { name: "answer the customer" });
    fireEvent.change(screen.getByLabelText("Status"), { target: { value: "completed" } });
    await waitFor(() => expect(release).toBeDefined());
    expect(screen.getByRole("link", { name: "answer the customer" })).toBeTruthy();
    expect(screen.queryByText("Loading ...")).toBeNull();
    release?.();
    await screen.findByText("No completed items");
    expect(screen.queryByRole("link", { name: "answer the customer" })).toBeNull();
  });

  it("waits for the answer before saying a changed filter matched nothing", async () => {
    let release: (() => void) | undefined;
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": (request) =>
          request.query.get("status") === "completed"
            ? new Promise((resolve) => {
                release = () => resolve({ items: [], next_cursor: null });
              })
            : { items: [], next_cursor: null },
      }),
    );
    await screen.findByText("No items yet");
    fireEvent.change(screen.getByLabelText("Status"), { target: { value: "completed" } });
    await waitFor(() => expect(release).toBeDefined());
    expect(screen.queryByText("No items yet")).toBeNull();
    expect(screen.queryByText("No completed items")).toBeNull();
    expect(screen.queryByText(/0.*loaded/)).toBeNull();
    expect(screen.getByText("Loading ...")).toBeTruthy();
    release?.();
    await screen.findByText("No completed items");
  });

  it("shows the loading state", async () => {
    renderApp(PAGE, routes({ "GET /annotation-queues/{queue_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says when the queue is gone, and offers the way back", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          new ApiFailure(404, "not_found", "annotation queue not found"),
      }),
    );
    await screen.findByText("annotation queue not found");
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    expect(screen.getByRole("link", { name: "All review queues" })).toBeTruthy();
  });

  it("reads items a page at a time and one run per row on the page", async () => {
    const page = Array.from({ length: 50 }, (_, index) =>
      runItem({ id: `item-${index}`, run_id: `run-${index}`, trace_id: `trace-${index}` }),
    );
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": (request) =>
          request.query.get("cursor")
            ? { items: [], next_cursor: null }
            : { items: page, next_cursor: "more" },
      }),
    );
    await screen.findAllByRole("row");
    await waitFor(() =>
      expect(api.requestsTo("GET /annotation-queues/{queue_id}/items").length).toBeGreaterThan(0),
    );
    // A virtualized table reads no run for rows outside its window.
    await waitFor(() => expect(api.requestsTo("GET /runs/{run_id}").length).toBeGreaterThan(0));
    expect(api.requestsTo("GET /runs/{run_id}").length).toBeLessThan(page.length);
  });

  it("keeps an item's Remove inside its cell, so its focus ring is whole", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [runItem()],
          next_cursor: null,
        }),
      }),
    );
    const remove = await screen.findByRole("button", { name: `Remove ${RUN_ID}` });
    expect(remove.className).not.toMatch(/-ml-/);
  });

  it("removes an item after asking, and refreshes", async () => {
    let items = [runItem()];
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({ items, next_cursor: null }),
        "DELETE /annotation-queues/{queue_id}/items/{item_id}": () => {
          items = [];
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: `Remove ${RUN_ID}` }));
    fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
    await screen.findByText("No items yet");
    expect(api.requestsTo("DELETE /annotation-queues/{queue_id}/items/{item_id}")[0]?.path).toBe(
      `/annotation-queues/${QUEUE_ID}/items/${ITEM_ID}`,
    );
  });

  it("names the edit form for what it is, not for its button", async () => {
    renderApp(PAGE, routes());
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    expect(await screen.findByRole("form", { name: "Edit review queue" })).toBeTruthy();
  });

  it("saves an edit whole, carrying rubric text the form has no control for", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({
            rubric_items: [
              rubricItem({
                feedback_key: "quality",
                value_descriptions: { good: "It helped" },
                score_descriptions: { "1": "best" },
              }),
            ],
          }),
        "PUT /annotation-queues/{queue_id}": () => queue({ name: "renamed" }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "renamed" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.requestsTo("PUT /annotation-queues/{queue_id}")).toHaveLength(1),
    );
    const body = api.requestsTo("PUT /annotation-queues/{queue_id}")[0]?.body as {
      rubric_items: unknown[];
    };
    expect(body.rubric_items).toEqual([
      {
        feedback_key: "quality",
        description: null,
        is_required: false,
        value_descriptions: { good: "It helped" },
        score_descriptions: { "1": "best" },
      },
    ]);
    await screen.findByText("Saved.");
  });

  it("leaves a rubric row's value text behind when its key changes", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => ({
          items: [
            feedbackConfig("quality", { type: "continuous", min: 0, max: 1 }),
            feedbackConfig("other", { type: "continuous", min: 0, max: 1 }),
          ],
        }),
        "GET /annotation-queues/{queue_id}": () =>
          queue({
            rubric_items: [
              rubricItem({
                feedback_key: "quality",
                value_descriptions: { good: "for quality only" },
                score_descriptions: { "1": "best quality" },
              }),
            ],
          }),
        "PUT /annotation-queues/{queue_id}": () => queue(),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const key = await screen.findByLabelText("Feedback key 1");
    await within(key).findByRole("option", { name: "other" });
    fireEvent.change(key, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.requestsTo("PUT /annotation-queues/{queue_id}")).toHaveLength(1),
    );
    const body = api.requestsTo("PUT /annotation-queues/{queue_id}")[0]?.body as {
      rubric_items: unknown[];
    };
    expect(body.rubric_items).toEqual([
      { feedback_key: "other", description: null, is_required: false },
    ]);
  });

  it("keeps the rows when the items cannot be read again, and says they may be stale", async () => {
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": (request) =>
          request.query.get("cursor")
            ? new ApiFailure(500, "internal", "next page down")
            : { items: [runItem()], next_cursor: "more" },
      }),
    );
    await screen.findByRole("link", { name: "answer the customer" });
    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "answer the customer" })).toBeTruthy();
    expect(queryClient).toBeTruthy();
  });

  it("reads the queue's counts again after an item is removed", async () => {
    let items = [runItem()];
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({
            item_counts: { pending: items.length, completed: 0, skipped: 0, reserved: 0 },
          }),
        "GET /annotation-queues/{queue_id}/items": () => ({ items, next_cursor: null }),
        "DELETE /annotation-queues/{queue_id}/items/{item_id}": () => {
          items = [];
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: `Remove ${RUN_ID}` }));
    expect(screen.getByText("Pending").parentElement?.textContent).toContain("1");
    fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
    await screen.findByText("No items yet");
    await waitFor(() =>
      expect(screen.getByText("Pending").parentElement?.textContent).toContain("0"),
    );
  });

  it("shows what a save changed, by reading the queue again", async () => {
    let name = "support answers";
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () => queue({ name }),
        "PUT /annotation-queues/{queue_id}": () => {
          name = "renamed";
          return queue({ name });
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "renamed" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("heading", { name: "renamed" })).toBeTruthy();
  });

  it("hands focus to Status when the removed row goes away", async () => {
    let items = [runItem()];
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({ items, next_cursor: null }),
        "DELETE /annotation-queues/{queue_id}/items/{item_id}": () => {
          items = [];
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: `Remove ${RUN_ID}` }));
    // The keyboard is on the button, as in a browser: fireEvent alone moves no focus.
    const confirm = await screen.findByRole("button", { name: "Remove" });
    confirm.focus();
    fireEvent.click(confirm);
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Status")));
  });

  it("shows a refused removal in the dialog and keeps the item", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}/items": () => ({
          items: [runItem()],
          next_cursor: null,
        }),
        "DELETE /annotation-queues/{queue_id}/items/{item_id}": () =>
          new ApiFailure(404, "not_found", "annotation item not found"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: `Remove ${RUN_ID}` }));
    fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
    expect(await screen.findByText("annotation item not found")).toBeTruthy();
    expect(screen.getByRole("link", { name: "answer the customer" })).toBeTruthy();
  });

  it("hands focus to the rubric when a removed row leaves no Add rubric item", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () => ({ items: [] }),
        "GET /annotation-queues/{queue_id}": () =>
          queue({ rubric_items: [rubricItem({ feedback_key: "quality" })] }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const remove = await screen.findByRole("button", { name: "Remove rubric item 1" });
    remove.focus();
    fireEvent.click(remove);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("region", { name: "Rubric" })),
    );
  });

  it("marks a refused reservation length beside its field when saving", async () => {
    renderApp(
      PAGE,
      routes({
        "PUT /annotation-queues/{queue_id}": () =>
          new ApiFailure(400, "validation", "must be 1 to 86400", {
            details: { field: "reservation_seconds" },
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const field = await screen.findByLabelText("Reservation, seconds");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("must be 1 to 86400")).toBeTruthy();
    expect(field.getAttribute("aria-invalid")).toBe("true");
  });

  it("deletes after asking, and goes back to the list", async () => {
    const { api, router } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues": () => ({ items: [], next_cursor: null }),
        "DELETE /annotation-queues/{queue_id}": () => undefined,
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("Feedback already submitted is kept.")).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/queues`));
    expect(api.requestsTo("DELETE /annotation-queues/{queue_id}")).toHaveLength(1);
  });
});
