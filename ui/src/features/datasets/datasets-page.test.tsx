import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import { OTHER_WORKSPACE_ID, WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const DATASETS = `/w/${WORKSPACE_ID}/datasets`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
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

describe("the datasets list", () => {
  it("shows name, examples and version, and links to the dataset", async () => {
    renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({
          items: [
            dataset({
              description: "from support tickets",
              latest_version: 12,
              example_count: 340,
            }),
          ],
          next_cursor: null,
        }),
      }),
    );

    const row = await screen.findByRole("row", { name: /golden answers/ });
    expect(within(row).getByText("from support tickets")).toBeTruthy();
    expect(within(row).getByText("340")).toBeTruthy();
    expect(within(row).getByText("12")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "golden answers" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`,
    );
  });

  it("shows a count that a screen reader hears", async () => {
    renderApp(
      DATASETS,
      routes({ "GET /datasets": () => ({ items: [dataset()], next_cursor: null }) }),
    );
    expect(await screen.findByText("1")).toBeTruthy();
    expect(document.querySelector("output")?.textContent).toContain("loaded");
  });

  it("first says it is loading", async () => {
    renderApp(DATASETS, routes({ "GET /datasets": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("offers to create the first dataset when there are none", async () => {
    renderApp(DATASETS, routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText("No datasets yet")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: "Create dataset" }).length).toBeGreaterThan(0);
  });

  it("separates nothing matching from nothing existing, and clears the search", async () => {
    const { api } = renderApp(
      `${DATASETS}?q=nothing`,
      routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }),
    );

    expect(await screen.findByText("No dataset has that name")).toBeTruthy();
    expect(api.requestsTo("GET /datasets")[0]?.query.get("name_contains")).toBe("nothing");
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await waitFor(() =>
      expect(api.requestsTo("GET /datasets").at(-1)?.query.has("name_contains")).toBe(false),
    );
  });

  it("leaves nothing in the URL when the search is emptied", async () => {
    const { router } = renderApp(
      `${DATASETS}?q=gold`,
      routes({ "GET /datasets": () => ({ items: [dataset()], next_cursor: null }) }),
    );

    const search = await screen.findByRole("searchbox");
    fireEvent.change(search, { target: { value: "" } });

    await waitFor(() => expect(router.state.location.searchStr).toBe(""));
  });

  it("drops the rows of another workspace while the next one loads", async () => {
    let calls = 0;
    const { api, router } = renderApp(
      DATASETS,
      routes({
        "GET /workspaces": () => ({ items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")] }),
        "GET /datasets": () => {
          calls += 1;
          return calls === 1 ? { items: [dataset()], next_cursor: null } : new Promise(() => {});
        },
      }),
    );
    await screen.findByRole("row", { name: /golden answers/ });

    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/datasets",
        params: { workspaceId: OTHER_WORKSPACE_ID },
      }),
    );
    await waitFor(() => expect(api.requestsTo("GET /datasets")).toHaveLength(2));

    expect(screen.queryByRole("row", { name: /golden answers/ })).toBeNull();
  });

  it("shows an error with its request id, and retries", async () => {
    let failing = true;
    renderApp(
      DATASETS,
      routes({
        "GET /datasets": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [dataset()], next_cursor: null },
      }),
    );

    expect(await screen.findByText(/Request id/)).toBeTruthy();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("row", { name: /golden answers/ })).toBeTruthy();
  });

  it("reads 50 at a time and asks for the next page by its cursor", async () => {
    const { api } = renderApp(
      DATASETS,
      routes({
        "GET /datasets": ({ query }) =>
          query.has("cursor")
            ? {
                items: [dataset({ id: "00000000-0000-4000-8000-00000000000d", name: "second" })],
                next_cursor: null,
              }
            : { items: [dataset()], next_cursor: "more" },
      }),
    );

    await screen.findByRole("row", { name: /golden answers/ });
    expect(api.requestsTo("GET /datasets")[0]?.query.get("limit")).toBe("50");
    expect(await screen.findByRole("row", { name: /second/ })).toBeTruthy();
    expect(api.requestsTo("GET /datasets").at(-1)?.query.get("cursor")).toBe("more");
  });
});

describe("creating a dataset", () => {
  const open = async () => {
    fireEvent.click(
      (await screen.findAllByRole("button", { name: "Create dataset" }))[0] as HTMLElement,
    );
    return screen.findByRole("dialog", { name: "Create dataset" });
  };

  it("posts the fields as typed and opens the new dataset", async () => {
    const { api, router } = renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({ items: [], next_cursor: null }),
        "POST /datasets": () => dataset(),
        "GET /datasets/{dataset_id}": () => dataset(),
        "GET /datasets/{dataset_id}/examples": () => ({ items: [], version: 0, next_cursor: null }),
      }),
    );

    const dialog = await open();
    fireEvent.change(within(dialog).getByLabelText("Name"), {
      target: { value: "golden answers" },
    });
    fireEvent.change(within(dialog).getByLabelText("Inputs schema"), {
      target: { value: '{"maximum": 12345678901234567890}' },
    });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));

    await waitFor(() => expect(api.requestsTo("POST /datasets")).toHaveLength(1));
    expect(api.requestsTo("POST /datasets")[0]?.rawBody).toContain(
      '"inputs_schema":{"maximum": 12345678901234567890}',
    );
    await waitFor(() => expect(router.state.location.pathname).toBe(`${DATASETS}/${DATASET_ID}`));
  });

  it("reads every other search of the list again after creating", async () => {
    const { api, queryClient } = renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
        "POST /datasets": () => dataset(),
        "GET /datasets/{dataset_id}": () => dataset(),
        "GET /datasets/{dataset_id}/examples": () => ({
          items: [],
          version: 3,
          next_cursor: null,
        }),
      }),
    );
    const anotherSearch = [WORKSPACE_ID, "datasets", { q: "other" }];
    queryClient.setQueryData(anotherSearch, { pages: [], pageParams: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Create dataset" }));
    const dialog = await screen.findByRole("dialog", { name: "Create dataset" });
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "new" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));

    await waitFor(() => expect(api.requestsTo("POST /datasets")).toHaveLength(1));
    await waitFor(() => expect(queryClient.getQueryState(anotherSearch)?.isInvalidated).toBe(true));
  });

  it("marks the name when it is taken, and keeps what was typed", async () => {
    renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({ items: [], next_cursor: null }),
        "POST /datasets": () =>
          new ApiFailure(409, "conflict", "a dataset of the workspace has this name"),
      }),
    );

    const dialog = await open();
    const name = within(dialog).getByLabelText("Name") as HTMLInputElement;
    fireEvent.change(name, { target: { value: "taken" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));

    expect(await within(dialog).findByRole("alert")).toBeTruthy();
    expect(within(dialog).getByText("a dataset of the workspace has this name")).toBeTruthy();
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(name.value).toBe("taken");
  });

  it("refuses JSON that is not an object before sending anything", async () => {
    const { api } = renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({ items: [], next_cursor: null }),
        "POST /datasets": () => dataset(),
      }),
    );

    const dialog = await open();
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "x" } });
    fireEvent.change(within(dialog).getByLabelText("Metadata"), { target: { value: "[1]" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));

    expect(await within(dialog).findByText("Must be a JSON object.")).toBeTruthy();
    expect(api.requestsTo("POST /datasets")).toHaveLength(0);
  });

  it("offers Try again when the server failed", async () => {
    let failing = true;
    const { api } = renderApp(
      DATASETS,
      routes({
        "GET /datasets": () => ({ items: [], next_cursor: null }),
        "POST /datasets": () => (failing ? new ApiFailure(500, "internal", "broken") : dataset()),
        "GET /datasets/{dataset_id}": () => dataset(),
        "GET /datasets/{dataset_id}/examples": () => ({ items: [], version: 0, next_cursor: null }),
      }),
    );

    const dialog = await open();
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "x" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));

    expect(await within(dialog).findByRole("button", { name: "Try again" })).toBeTruthy();
    failing = false;
    fireEvent.submit(within(dialog).getByRole("form", { name: "Create dataset" }));
    await waitFor(() => expect(api.requestsTo("POST /datasets")).toHaveLength(2));
  });
});
