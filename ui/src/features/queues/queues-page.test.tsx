import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { QUEUE_ID, feedbackConfig, queue } from "../../test/queue-fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/queues`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /datasets": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({
      items: [feedbackConfig("quality", { type: "continuous", min: 0, max: 1 })],
    }),
    "GET /annotation-queues": () => ({ items: [queue()], next_cursor: null }),
    "GET /annotation-queues/{queue_id}": () => queue(),
    "GET /annotation-queues/{queue_id}/items": () => ({ items: [], next_cursor: null }),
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

describe("the review queue list", () => {
  it("shows a queue's item counts and links to it", async () => {
    renderApp(PAGE, routes());
    const row = await screen.findByRole("row", { name: /support answers/ });
    const cells = within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells.slice(1, 5)).toEqual(["3", "1", "2", "1"]);
    expect(within(row).getByRole("link", { name: "support answers" }).getAttribute("href")).toBe(
      `${PAGE}/${QUEUE_ID}`,
    );
  });

  it("says what a queue is when there are none, and offers to make one", async () => {
    renderApp(PAGE, routes({ "GET /annotation-queues": () => ({ items: [], next_cursor: null }) }));
    await screen.findByText("No review queues yet");
    expect(screen.getByRole("link", { name: "Create a review queue" })).toBeTruthy();
  });

  it("shows the loading state while the first page is read", async () => {
    renderApp(PAGE, routes({ "GET /annotation-queues": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("shows a failure in place with its request id, and retries", async () => {
    let fail = true;
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues": () =>
          fail ? new ApiFailure(500, "internal", "boom") : { items: [queue()], next_cursor: null },
      }),
    );
    await screen.findByText("boom");
    expect(screen.getByText("req-test")).toBeTruthy();
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByRole("row", { name: /support answers/ });
  });

  it("reads the next page on scroll, and keeps the rows when it fails", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues": (request) =>
          request.query.get("cursor") === "page-2"
            ? new ApiFailure(500, "internal", "second page down")
            : {
                // Few enough to fit in view, so the table reads on without a scroll.
                items: Array.from({ length: 3 }, (_, index) =>
                  queue({ id: `queue-${index}`, name: `queue ${index}` }),
                ),
                next_cursor: "page-2",
              },
      }),
    );
    await screen.findByRole("row", { name: /queue 0/ });
    await screen.findByText(/may be out of date/);
    expect(screen.getByRole("row", { name: /queue 0/ })).toBeTruthy();
    expect(screen.getByText("more to load", { exact: false })).toBeTruthy();
  });

  it("asks for a name before it creates, and shows what the server refuses", async () => {
    const { api, router } = renderApp(
      `${PAGE}?create=true`,
      routes({
        "POST /annotation-queues": (request) =>
          (request.body as { name: string }).name === "taken"
            ? new ApiFailure(409, "name_taken", "that name is taken", {
                details: { field: "name" },
              })
            : queue({ name: "support answers" }),
      }),
    );
    const name = await screen.findByLabelText("Name");
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await screen.findByText("Enter a name.");
    expect(api.requestsTo("POST /annotation-queues")).toHaveLength(0);
    fireEvent.change(name, { target: { value: "taken" } });
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await screen.findByText("that name is taken");
    expect(name.getAttribute("aria-invalid")).toBe("true");
    fireEvent.change(name, { target: { value: "support answers" } });
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await waitFor(() => expect(router.state.location.pathname).toBe(`${PAGE}/${QUEUE_ID}`));
  });

  it("sends a rubric and an empty description as the contract asks", async () => {
    const { api } = renderApp(
      `${PAGE}?create=true`,
      routes({ "POST /annotation-queues": () => queue() }),
    );
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "q" } });
    fireEvent.click(await screen.findByRole("button", { name: "Add rubric item" }));
    fireEvent.change(await screen.findByLabelText("Feedback key 1"), {
      target: { value: "quality" },
    });
    fireEvent.click(screen.getByLabelText("Required"));
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await waitFor(() => expect(api.requestsTo("POST /annotation-queues")).toHaveLength(1));
    expect(api.requestsTo("POST /annotation-queues")[0]?.body).toEqual({
      name: "q",
      description: null,
      rubric_instructions: null,
      reservation_seconds: 900,
      default_dataset_id: null,
      rubric_items: [
        {
          feedback_key: "quality",
          description: null,
          is_required: true,
        },
      ],
    });
  });

  it("names the create form for what it is, not for its button", async () => {
    renderApp(`${PAGE}?create=true`, routes());
    expect(await screen.findByRole("form", { name: "New review queue" })).toBeTruthy();
  });

  it("drops a deleted queue from the list it came from", async () => {
    let deleted = false;
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues": () => ({
          items: deleted ? [] : [queue()],
          next_cursor: null,
        }),
        "GET /annotation-queues/{queue_id}": () => queue(),
        "GET /annotation-queues/{queue_id}/items": () => ({ items: [], next_cursor: null }),
        "DELETE /annotation-queues/{queue_id}": () => {
          deleted = true;
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("link", { name: "support answers" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(await screen.findByText("No review queues yet")).toBeTruthy();
  });

  it("shows a new queue in the list it was created from", async () => {
    let created = false;
    renderApp(
      PAGE,
      routes({
        "GET /annotation-queues": () => ({
          items: created ? [queue({ name: "fresh queue" })] : [],
          next_cursor: null,
        }),
        "GET /annotation-queues/{queue_id}": () => queue({ name: "fresh queue" }),
        "GET /annotation-queues/{queue_id}/items": () => ({ items: [], next_cursor: null }),
        "POST /annotation-queues": () => {
          created = true;
          return queue({ name: "fresh queue" });
        },
      }),
    );
    fireEvent.click(await screen.findByRole("link", { name: "New review queue" }));
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "fresh queue" } });
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await screen.findByRole("heading", { name: "fresh queue" });
    fireEvent.click(screen.getByRole("link", { name: "All review queues" }));
    expect(await screen.findByRole("link", { name: "fresh queue" })).toBeTruthy();
  });

  it("forgets a refused create when the form closes", async () => {
    renderApp(
      `${PAGE}?create=true`,
      routes({
        "POST /annotation-queues": () =>
          new ApiFailure(409, "name_taken", "that name is taken", { details: { field: "name" } }),
      }),
    );
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "taken" } });
    fireEvent.click(screen.getByRole("button", { name: "Create queue" }));
    await screen.findByText("that name is taken");
    fireEvent.click(screen.getByRole("link", { name: "All review queues" }));
    fireEvent.click(await screen.findByRole("link", { name: "New review queue" }));
    await screen.findByRole("button", { name: "Create queue" });
    expect(screen.queryByText("that name is taken")).toBeNull();
  });

  it("says where feedback keys come from when a workspace has none", async () => {
    renderApp(`${PAGE}?create=true`, routes({ "GET /feedback-configs": () => ({ items: [] }) }));
    await screen.findByText(/no feedback key yet/);
    expect(screen.getByRole("link", { name: "Feedback keys" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/settings/feedback-keys`,
    );
    expect(screen.queryByRole("button", { name: "Add rubric item" })).toBeNull();
  });
});
