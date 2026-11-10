import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import {
  EXPERIMENT_ID,
  aggregates,
  progress,
  runnerExperiment,
  sdkExperiment,
} from "../../test/experiment-fixtures.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/experiments`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /datasets/{dataset_id}": () => dataset(),
    "GET /experiments": () => ({ items: [sdkExperiment()], next_cursor: null }),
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

describe("the experiments list", () => {
  it("never keeps another workspace's rows on screen", async () => {
    const other = { ...workspace(), id: "00000000-0000-4000-8000-0000000000b2", name: "other" };
    const { router } = renderApp(
      PAGE,
      routes({
        "GET /workspaces": () => ({ items: [workspace(), other] }),
        "GET /experiments": ({ headers }) =>
          headers.get("x-workspace-id") === other.id
            ? new Promise(() => {})
            : { items: [sdkExperiment()], next_cursor: null },
      }),
    );
    await screen.findByRole("row", { name: /nightly run/ });
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/experiments",
        params: { workspaceId: other.id },
        search: {},
      }),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByRole("row", { name: /nightly run/ })).toBeNull();
  });

  it("shows what each experiment scored, and links to it", async () => {
    renderApp(PAGE, routes());
    const row = await screen.findByRole("row", { name: /nightly run/ });
    const inRow = within(row);
    expect(await inRow.findByText("golden answers")).toBeTruthy();
    expect(inRow.getByText("sdk")).toBeTruthy();
    expect(inRow.getByText("finished")).toBeTruthy();
    expect(inRow.getByText("4 / 5")).toBeTruthy();
    expect(inRow.getByText("25.0%")).toBeTruthy();
    expect(inRow.getByText("1.50 s")).toBeTruthy();
    expect(inRow.getByText("120")).toBeTruthy();
    expect(inRow.getByText("$0.0042")).toBeTruthy();
    expect(inRow.getByText("0.75")).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "correct" })).toBeTruthy();
    expect(inRow.getByRole("link", { name: "nightly run" }).getAttribute("href")).toBe(
      `${PAGE}/${EXPERIMENT_ID}`,
    );
  });

  it("keeps every value a narrow column cuts on hover", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments": () => ({
          items: [
            sdkExperiment({
              example_count: 1200,
              planned_example_count: 2500,
              aggregates: aggregates({ total_tokens: 123456789 }),
            }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const row = await screen.findByRole("row", { name: /nightly run/ });
    expect(within(row).getByTitle("1,200 / 2,500")).toBeTruthy();
    expect(within(row).getByTitle("123,456,789")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "nightly run" }).title).toBe("nightly run");
    expect(await within(row).findByTitle("golden answers")).toBeTruthy();
  });

  it("marks an error rate above zero and leaves a clean one alone", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments": () => ({
          items: [
            sdkExperiment({
              id: "clean",
              name: "clean run",
              aggregates: aggregates({ error_count: 0, error_rate: 0 }),
            }),
            sdkExperiment({ id: "failing", name: "failing run" }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const failing = await screen.findByRole("row", { name: /failing run/ });
    expect(within(failing).getByText("25.0%").closest(".text-accent")).not.toBeNull();
    const clean = screen.getByRole("row", { name: /clean run/ });
    expect(within(clean).getByText("0.0%").closest(".text-accent")).toBeNull();
  });

  it("never draws an unknown as 0", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments": () => ({
          items: [
            sdkExperiment({
              planned_example_count: null,
              aggregates: aggregates({
                error_rate: null,
                latency_p50_ms: null,
                total_cost: null,
                feedback_stats: {},
              }),
            }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const row = await screen.findByRole("row", { name: /nightly run/ });
    expect(within(row).getAllByText("-")).toHaveLength(3);
    expect(within(row).getByText("4")).toBeTruthy();
  });

  it("says what stopped a run whose dataset was deleted, and reads the dataset as deleted", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments": () => ({
          items: [
            runnerExperiment({
              status: "finished",
              progress: progress({ state: "finished", stop_reason: "dataset_deleted" }),
            }),
          ],
          next_cursor: null,
        }),
        "GET /datasets/{dataset_id}": () => new ApiFailure(404, "not_found", "no such dataset"),
      }),
    );
    const row = await screen.findByRole("row", { name: /nightly run/ });
    expect(within(row).getByText("dataset deleted").className).toContain("text-accent");
    expect(await within(row).findByText("deleted")).toBeTruthy();
  });

  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "GET /experiments": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says none exist yet, and how to make one", async () => {
    renderApp(PAGE, routes({ "GET /experiments": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText("No experiments yet")).toBeTruthy();
    expect(screen.getByText("evaluate()")).toBeTruthy();
    expect(screen.getByRole("link", { name: "New experiment" }).getAttribute("href")).toBe(
      `${PAGE}/new`,
    );
  });

  it("shows a failed first read with its request id, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /experiments": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [sdkExperiment()], next_cursor: null },
      }),
    );
    expect(await screen.findByText("req-test")).toBeTruthy();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("row", { name: /nightly run/ })).toBeTruthy();
  });

  it("keeps the rows when a next page fails, and says they may be stale", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments": ({ query }) =>
          query.has("cursor")
            ? new ApiFailure(500, "internal", "broken")
            : { items: [sdkExperiment()], next_cursor: "page-2" },
      }),
    );
    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("row", { name: /nightly run/ })).toBeTruthy();
  });

  it("does not ask again for a next page that failed, until Try again", async () => {
    let failing = true;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments": async ({ query }) => {
          if (!query.has("cursor")) {
            return { items: [sdkExperiment()], next_cursor: "page-2" };
          }
          // Long enough to render as loading, as a real failure is.
          await new Promise((resolve) => setTimeout(resolve, 20));
          return failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [], next_cursor: null };
        },
      }),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    const nextPageReads = () =>
      api.requestsTo("GET /experiments").filter((request) => request.query.has("cursor")).length;
    await act(() => new Promise<void>((resolve) => setTimeout(resolve, 100)));
    expect(nextPageReads()).toBe(1);
    const firstPageReads = api.requestsTo("GET /experiments").length - nextPageReads();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() => expect(nextPageReads()).toBe(2));
    expect(api.requestsTo("GET /experiments").length - nextPageReads()).toBe(firstPageReads);
  });

  it("reads pages of 50 by cursor and says when more are left", async () => {
    let second = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments": ({ query }) => {
          if (query.has("cursor")) {
            second = true;
            return new Promise(() => {});
          }
          return { items: [sdkExperiment()], next_cursor: "page-2" };
        },
      }),
    );
    await screen.findByRole("row", { name: /nightly run/ });
    await waitFor(() => expect(second).toBe(true));
    const [first, next] = api.requestsTo("GET /experiments");
    expect(first?.query.get("limit")).toBe("50");
    expect(next?.query.get("cursor")).toBe("page-2");
    expect(screen.getByText(/more to load/)).toBeTruthy();
  });
});

describe("the dataset filter", () => {
  it("keeps the rows of the last filter on screen while the next answer is on its way", async () => {
    renderApp(
      `${PAGE}?dataset=${DATASET_ID}`,
      routes({
        "GET /experiments": ({ query }) =>
          query.has("dataset_id")
            ? { items: [sdkExperiment()], next_cursor: null }
            : new Promise(() => {}),
      }),
    );
    await screen.findByRole("row", { name: /nightly run/ });
    const select = screen.getByRole("combobox", { name: /Dataset/ });
    await within(select).findByRole("option", { name: "golden answers" });
    fireEvent.change(select, { target: { value: "" } });
    await waitFor(() =>
      expect(screen.getByRole<HTMLSelectElement>("combobox", { name: /Dataset/ }).value).toBe(""),
    );
    expect(screen.getByRole("row", { name: /nightly run/ })).toBeTruthy();
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it("starts a new list from the top", async () => {
    const many = Array.from({ length: 60 }, (_, index) =>
      sdkExperiment({ id: `experiment-${index}`, name: `run ${index}` }),
    );
    renderApp(
      PAGE,
      routes({
        "GET /experiments": ({ query }) =>
          query.has("dataset_id")
            ? { items: [sdkExperiment({ id: "only", name: "only run" })], next_cursor: null }
            : { items: many, next_cursor: null },
      }),
    );
    await screen.findByRole("row", { name: /run 0/ });
    const select = screen.getByRole("combobox", { name: /Dataset/ });
    await within(select).findByRole("option", { name: "golden answers" });
    const scroller = screen.getByRole("table", { name: "Experiments" })
      .parentElement as HTMLElement;
    scroller.scrollTop = 880;
    fireEvent.scroll(scroller);
    fireEvent.change(select, { target: { value: DATASET_ID } });
    await screen.findByRole("row", { name: /only run/ });
    expect(scroller.scrollTop).toBe(0);
  });

  it("does not say nothing was found while another filter's answer is on its way", async () => {
    renderApp(
      `${PAGE}?dataset=${DATASET_ID}`,
      routes({
        "GET /experiments": ({ query }) =>
          query.has("dataset_id") ? { items: [], next_cursor: null } : new Promise(() => {}),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Clear filter" }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByText("No experiments yet")).toBeNull();
    expect(screen.queryByText("No experiments on this dataset")).toBeNull();
    expect(screen.queryByText(/loaded/)).toBeNull();
  });

  it("reads one dataset's experiments, from the URL", async () => {
    const { api } = renderApp(`${PAGE}?dataset=${DATASET_ID}`, routes());
    await screen.findByRole("row", { name: /nightly run/ });
    expect(api.requestsTo("GET /experiments")[0]?.query.get("dataset_id")).toBe(DATASET_ID);
    expect(screen.getByRole<HTMLSelectElement>("combobox", { name: /Dataset/ }).value).toBe(
      DATASET_ID,
    );
    expect(screen.getByRole("link", { name: "New experiment" }).getAttribute("href")).toBe(
      `${PAGE}/new?dataset=${DATASET_ID}`,
    );
  });

  it("changes the URL when one is picked", async () => {
    const { router, api } = renderApp(PAGE, routes());
    await screen.findByRole("row", { name: /nightly run/ });
    const select = screen.getByRole("combobox", { name: /Dataset/ });
    await within(select).findByRole("option", { name: "golden answers" });
    fireEvent.change(select, { target: { value: DATASET_ID } });
    await waitFor(() => expect(router.state.location.search).toEqual({ dataset: DATASET_ID }));
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments").at(-1)?.query.get("dataset_id")).toBe(DATASET_ID),
    );
  });

  it("separates nothing matching from nothing existing, and hands focus on", async () => {
    const { router } = renderApp(
      `${PAGE}?dataset=${DATASET_ID}`,
      routes({
        "GET /experiments": ({ query }) =>
          query.has("dataset_id")
            ? { items: [], next_cursor: null }
            : { items: [sdkExperiment()], next_cursor: null },
      }),
    );
    expect(await screen.findByText("No experiments on this dataset")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Clear filter" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
    await screen.findByRole("row", { name: /nightly run/ });
    expect(document.activeElement).toBe(screen.getByRole("combobox", { name: /Dataset/ }));
  });

  it("says when the datasets could not be read, keeps the list, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /datasets": () =>
          failing
            ? new ApiFailure(500, "internal", "broken datasets")
            : { items: [dataset()], next_cursor: null },
      }),
    );
    expect(await screen.findByText("broken datasets")).toBeTruthy();
    expect(screen.getByRole("table", { name: "Experiments" })).toBeTruthy();
    const retry = screen.getByRole("button", { name: "Try again" });
    failing = false;
    retry.focus();
    fireEvent.click(retry);
    const select = screen.getByRole("combobox", { name: /Dataset/ });
    await within(select).findByRole("option", { name: "golden answers" });
    await waitFor(() => expect(document.activeElement).toBe(select));
  });

  it("says the datasets are loading", async () => {
    renderApp(PAGE, routes({ "GET /datasets": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading datasets ...")).toBeTruthy();
  });

  it("keeps a filtered id the loaded datasets do not include", async () => {
    renderApp(
      `${PAGE}?dataset=older`,
      routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }),
    );
    await screen.findByRole("row", { name: /nightly run/ });
    const select = screen.getByRole<HTMLSelectElement>("combobox", { name: /Dataset/ });
    await waitFor(() => expect(select.value).toBe("older"));
  });
});
