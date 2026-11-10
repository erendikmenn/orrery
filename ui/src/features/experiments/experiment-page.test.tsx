import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import { CREDENTIAL_ID, credential } from "../../test/evaluator-fixtures.ts";
import {
  EXPERIMENT_ID,
  aggregates,
  comparison,
  comparisonRow,
  comparisonRun,
  progress,
  runnerExperiment,
  sdkExperiment,
} from "../../test/experiment-fixtures.ts";
import { ApiFailure, RawReply, type FakeRoutes } from "../../test/fake-api.ts";
import { experimentKey } from "./queries.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const LIST = `/w/${WORKSPACE_ID}/experiments`;
const PAGE = `${LIST}/${EXPERIMENT_ID}`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /datasets/{dataset_id}": () => dataset(),
    "GET /experiments": () => ({ items: [sdkExperiment()], next_cursor: null }),
    "GET /experiments/{experiment_id}": () => sdkExperiment(),
    "POST /experiments/compare": () => comparison([comparisonRow([comparisonRun()])]),
    "GET /provider-credentials": () => ({ items: [credential()] }),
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

describe("an experiment of the SDK", () => {
  it("links Compare to this experiment, so the comparison opens on it", async () => {
    renderApp(PAGE, routes());
    const compare = await screen.findByRole("link", { name: "Compare" });
    expect(compare.getAttribute("href")).toContain(`ids=${EXPERIMENT_ID}`);
  });

  it("shows its facts, scores and how many examples of those planned", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByRole("heading", { name: "nightly run", level: 1 })).toBeTruthy();
    const link = await screen.findByRole("link", { name: "golden answers" });
    expect(link.className).toContain("min-h-11");
    expect(link.className).toContain("-my-3.25");
    const examples = screen.getByText("Examples").parentElement as HTMLElement;
    expect(examples.textContent).toContain("4");
    expect(examples.textContent).toContain("of 5");
    expect(screen.getByText("1 (25.0%)")).toBeTruthy();
    const feedback = screen.getByRole("region", { name: "Feedback" });
    expect(within(feedback).getByText("correct")).toBeTruthy();
    expect(within(feedback).getByText("0.75")).toBeTruthy();
  });

  it("hides Cancel and Retry, and has no progress", async () => {
    renderApp(PAGE, routes());
    await screen.findByRole("heading", { name: "nightly run", level: 1 });
    expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull();
    expect(screen.queryByRole("region", { name: "Progress" })).toBeNull();
    expect(screen.queryByRole("link", { name: "See this experiment's jobs" })).toBeNull();
  });

  it("says a running status is derived", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => sdkExperiment({ status: "running" }),
      }),
    );
    expect(await screen.findByText(/worked out from its runs/)).toBeTruthy();
  });

  it("shows summary feedback apart", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          sdkExperiment({
            aggregates: aggregates({ summary_feedback_stats: { f1: { n: 1, avg: 0.5 } } }),
          }),
      }),
    );
    const summary = await screen.findByRole("region", { name: "Summary feedback" });
    expect(within(summary).getByText("f1")).toBeTruthy();
  });
});

describe("an experiment of orrery's runner", () => {
  const running = () => routes({ "GET /experiments/{experiment_id}": () => runnerExperiment() });

  it("shows progress: planned, pending, and targets and evaluations by status", async () => {
    renderApp(PAGE, running());
    const panel = await screen.findByRole("region", { name: "Progress" });
    const fact = (label: string) =>
      within(panel).getAllByText(label)[0]?.parentElement?.textContent;
    expect(fact("Planned runs")).toContain("8");
    expect(fact("Not queued yet")).toContain("3");
    expect(within(panel).getByRole("heading", { name: "Targets" })).toBeTruthy();
    expect(within(panel).getByRole("heading", { name: "Evaluations" })).toBeTruthy();
    expect(within(panel).getByText(/waits until a worker takes it/)).toBeTruthy();
  });

  it("says a worker is needed when only evaluator jobs wait", async () => {
    const none = { queued: 0, leased: 0, succeeded: 0, failed: 0, cancelled: 0 };
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            progress: progress({
              pending_runs: 0,
              targets: { ...none, succeeded: 8 },
              evaluations: { ...none, queued: 8 },
            }),
          }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Progress" });
    expect(within(panel).getByText(/waits until a worker takes it/)).toBeTruthy();
  });

  it("does not say a worker is needed once nothing is queued", async () => {
    const none = { queued: 0, leased: 0, succeeded: 0, failed: 0, cancelled: 0 };
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            progress: progress({
              pending_runs: 0,
              targets: { ...none, succeeded: 8 },
              evaluations: { ...none, succeeded: 8 },
            }),
          }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Progress" });
    expect(within(panel).queryByText(/waits until a worker takes it/)).toBeNull();
  });

  it("marks failed jobs, and only those", async () => {
    renderApp(PAGE, running());
    const panel = await screen.findByRole("region", { name: "Progress" });
    const failed = within(panel).getAllByText("Failed");
    expect(failed[0]?.parentElement?.querySelector(".text-accent")).toBeNull();
    expect(failed[1]?.parentElement?.querySelector(".text-accent")).not.toBeNull();
  });

  it("says what it runs, with the target's numbers as stored", async () => {
    const stored = runnerExperiment();
    const text = JSON.stringify(stored).replace(
      '"model":"gpt-4o-mini"',
      '"model":"gpt-4o-mini","seed":12345678901234567890',
    );
    renderApp(PAGE, routes({ "GET /experiments/{experiment_id}": () => new RawReply(text) }));
    const panel = await screen.findByRole("region", { name: "What it runs" });
    expect(within(panel).getByRole("region", { name: "Target" }).textContent).toContain(
      "12345678901234567890",
    );
    expect(within(panel).getByRole("heading", { name: "Target", level: 3 })).toBeTruthy();
    expect(await within(panel).findByText("openrouter main")).toBeTruthy();
    expect(
      within(panel).getByRole("link", { name: "correctness, revision 2" }).getAttribute("href"),
    ).toContain("revision=2");
  });

  it("lets a long feedback key and evaluator name wrap rather than widen the page", async () => {
    const long = `retrieval_context_precision_${"x".repeat(40)}`;
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            aggregates: aggregates({ feedback_stats: { [long]: { n: 1, avg: 0.5 } } }),
            runner_config: {
              ...(runnerExperiment().runner_config as NonNullable<
                ReturnType<typeof runnerExperiment>["runner_config"]
              >),
              evaluators: [
                { evaluator_id: "e", revision: 1, name: long, feedback_keys: ["correct"] },
              ],
            },
          }),
      }),
    );
    const feedback = await screen.findByRole("region", { name: "Feedback" });
    expect(within(feedback).getByText(long).className).toContain("wrap-anywhere");
    const panel = screen.getByRole("region", { name: "What it runs" });
    expect(within(panel).getByRole("link", { name: new RegExp(long) }).className).toContain(
      "wrap-anywhere",
    );
  });

  it("links to its jobs", async () => {
    renderApp(PAGE, running());
    const link = await screen.findByRole("link", { name: "See this experiment's jobs" });
    expect(link.getAttribute("href")).toContain(`experiment_id=${EXPERIMENT_ID}`);
  });

  it("states a deleted dataset in words", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            status: "finished",
            progress: progress({ state: "finished", stop_reason: "dataset_deleted" }),
          }),
        "GET /datasets/{dataset_id}": () => new ApiFailure(404, "not_found", "no such dataset"),
      }),
    );
    expect(await screen.findByText(/Its dataset was deleted/)).toBeTruthy();
    expect(await screen.findByText("deleted")).toBeTruthy();
  });

  it("offers no Cancel once it has stopped", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({ status: "finished", progress: progress({ state: "finished" }) }),
      }),
    );
    await screen.findByRole("button", { name: "Retry failed" });
    expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull();
  });

  it("offers no Retry once its dataset was deleted", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            status: "finished",
            progress: progress({ state: "finished", stop_reason: "dataset_deleted" }),
          }),
      }),
    );

    await screen.findByText(/Its dataset was deleted/);
    expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull();
  });

  it("offers no Retry for a finished run whose dataset was deleted later", async () => {
    // The server stamps stop_reason only on what was running at the deletion.
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({ status: "finished", progress: progress({ state: "finished" }) }),
        "GET /datasets/{dataset_id}": () => new ApiFailure(404, "not_found", "no such dataset"),
      }),
    );

    await screen.findByText("deleted");
    expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull();
  });

  it("keeps Retry when the dataset could not be read for another reason", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({ status: "finished", progress: progress({ state: "finished" }) }),
        "GET /datasets/{dataset_id}": () => new ApiFailure(403, "forbidden", "not yours"),
      }),
    );

    await screen.findByText(/not yours/);
    expect(screen.getByRole("button", { name: "Retry failed" })).toBeTruthy();
  });

  it("still handles the 409 when the dataset goes under the page, and hides Retry", async () => {
    let gone = false;
    const { api } = renderApp(
      PAGE,
      routes({
        // The experiment had ended, so the deletion leaves its stop_reason null.
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({ status: "finished", progress: progress({ state: "finished" }) }),
        "GET /datasets/{dataset_id}": () =>
          gone ? new ApiFailure(404, "not_found", "no such dataset") : dataset(),
        "POST /experiments/{experiment_id}/retry": () => {
          gone = true;
          return new ApiFailure(409, "conflict", "its dataset was deleted");
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    const before = api.requestsTo("GET /experiments/{experiment_id}").length;

    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));

    expect(await within(dialog).findByText("its dataset was deleted")).toBeTruthy();
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(before),
    );
    await waitFor(() => expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull());
    expect(screen.getByRole("dialog", { name: "Retry failed" })).toBe(dialog);
    // What was read before the deletion no longer links to a dataset that is gone.
    expect(screen.queryByRole("link", { name: "golden answers" })).toBeNull();
    expect(await screen.findByText("deleted")).toBeTruthy();
  });

  it("offers neither once cancelled", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({ status: "finished", progress: progress({ state: "cancelled" }) }),
      }),
    );
    await screen.findByRole("region", { name: "Progress" });
    expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull();
  });
});

describe("cancelling", () => {
  it("asks, posts, says so and hands focus on when Cancel goes away", async () => {
    let cancelled = false;
    const current = () =>
      cancelled
        ? runnerExperiment({ status: "finished", progress: progress({ state: "cancelled" }) })
        : runnerExperiment();
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": current,
        "POST /experiments/{experiment_id}/cancel": () => {
          cancelled = true;
          return current();
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Cancel run" }));
    const dialog = await screen.findByRole("dialog", { name: "Cancel run" });
    // A press leaves focus on what was pressed, which fireEvent alone does not do.
    const confirm = within(dialog).getByRole("button", { name: "Cancel run" });
    confirm.focus();
    fireEvent.click(confirm);
    expect(await screen.findByText(/Runs already written stay/)).toBeTruthy();
    expect(api.requestsTo("POST /experiments/{experiment_id}/cancel")).toHaveLength(1);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Delete" }));
  });

  it("shows a 409's message where the action was, and reads the experiment again", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/{experiment_id}/cancel": () =>
          new ApiFailure(409, "conflict", "the experiment has finished"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Cancel run" }));
    const dialog = await screen.findByRole("dialog", { name: "Cancel run" });
    const before = api.requestsTo("GET /experiments/{experiment_id}").length;
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel run" }));
    expect(await within(dialog).findByText("the experiment has finished")).toBeTruthy();
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(before),
    );
  });
});

describe("retrying", () => {
  it("says it spends money, then posts", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/{experiment_id}/retry": () => runnerExperiment(),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    expect(within(dialog).getByText(/spends money through the credential/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));
    expect(await screen.findByText("Failed items are queued again.")).toBeTruthy();
    expect(api.requestsTo("POST /experiments/{experiment_id}/retry")).toHaveLength(1);
  });

  it("shows a 409's message where the action was", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/{experiment_id}/retry": () =>
          new ApiFailure(409, "conflict", "the experiment was cancelled"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));
    expect(await within(dialog).findByText("the experiment was cancelled")).toBeTruthy();
  });

  it("reads the experiment and its results again after a retry", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            status: "finished",
            progress: progress({ state: "finished", pending_runs: 0 }),
          }),
        "POST /experiments/{experiment_id}/retry": () => runnerExperiment(),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    const results = screen.getByRole("region", { name: "Results" });
    await within(results).findByRole("table", { name: "Results" });
    const reads = api.requestsTo("GET /experiments/{experiment_id}").length;
    const compares = api.requestsTo("POST /experiments/compare").length;
    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));
    await screen.findByText("Failed items are queued again.");
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(reads),
    );
    await waitFor(() =>
      expect(api.requestsTo("POST /experiments/compare").length).toBeGreaterThan(compares),
    );
  });

  it("reads the experiment again after a 409, since this page was out of date", async () => {
    let cancelled = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            status: "finished",
            progress: progress({ state: cancelled ? "cancelled" : "finished", pending_runs: 0 }),
          }),
        "POST /experiments/{experiment_id}/retry": () => {
          cancelled = true;
          return new ApiFailure(409, "conflict", "the experiment was cancelled");
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    const before = api.requestsTo("GET /experiments/{experiment_id}").length;
    const results = screen.getByRole("region", { name: "Results" });
    await within(results).findByRole("table", { name: "Results" });
    const compares = api.requestsTo("POST /experiments/compare").length;
    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));
    expect(await within(dialog).findByText("the experiment was cancelled")).toBeTruthy();
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(before),
    );
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(compares);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Retry failed" })).toBeNull());
  });

  it("leaves the page alone after a failure that is not a 409", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          runnerExperiment({
            status: "finished",
            progress: progress({ state: "finished", pending_runs: 0 }),
          }),
        "POST /experiments/{experiment_id}/retry": () => new ApiFailure(500, "internal", "broken"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Retry failed" }));
    const dialog = await screen.findByRole("dialog", { name: "Retry failed" });
    const before = api.requestsTo("GET /experiments/{experiment_id}").length;
    fireEvent.click(within(dialog).getByRole("button", { name: "Retry failed items" }));
    await within(dialog).findByText("broken");
    expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBe(before);
  });
});

describe("deleting", () => {
  it("deletes the project of that id and returns to the list", async () => {
    const { api, router } = renderApp(
      PAGE,
      routes({ "DELETE /projects/{project_id}": () => undefined }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete experiment" });
    expect(within(dialog).getByText(/stay readable by run and trace id/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete experiment" }));
    await waitFor(() => expect(router.state.location.pathname).toBe(LIST));
    expect(api.requestsTo("DELETE /projects/{project_id}")[0]?.path).toBe(
      `/projects/${EXPERIMENT_ID}`,
    );
  });
});

describe("what a delete changes", () => {
  it("makes the list read again, without the deleted one kept from the cache", async () => {
    let deleted = false;
    const { api, router, queryClient } = renderApp(
      LIST,
      routes({
        "GET /experiments": () => ({
          items: deleted ? [] : [sdkExperiment()],
          next_cursor: null,
        }),
        "DELETE /projects/{project_id}": () => {
          deleted = true;
          return undefined;
        },
      }),
    );
    const row = await screen.findByRole("row", { name: /nightly run/ });
    const listReads = api.requestsTo("GET /experiments").length;
    fireEvent.click(within(row).getByRole("link", { name: "nightly run" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete experiment" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete experiment" }));
    await waitFor(() => expect(router.state.location.pathname).toBe(LIST));
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments").length).toBeGreaterThan(listReads),
    );
    expect(await screen.findByText("No experiments yet")).toBeTruthy();
    expect(queryClient.getQueryState(experimentKey(WORKSPACE_ID, EXPERIMENT_ID))).toBeUndefined();
  });
});

describe("the results of an experiment", () => {
  it("reads them with this one id, in pages of 50 and with no time range", async () => {
    const { api } = renderApp(PAGE, routes());
    await screen.findByRole("table", { name: "Results" });
    expect(api.requestsTo("POST /experiments/compare")[0]?.body).toEqual({
      experiment_ids: [EXPERIMENT_ID],
      cursor: null,
      limit: 50,
    });
  });

  it("shows input, reference, output and scores, and links to the trace", async () => {
    renderApp(PAGE, routes());
    const table = await screen.findByRole("table", { name: "Results" });
    const row = await within(table).findByRole("row", { name: /six times seven/ });
    const inRow = within(row);
    expect(inRow.getByText('{"answer":"42"}')).toBeTruthy();
    expect(inRow.getByText('{"output":"forty-two"}')).toBeTruthy();
    expect(inRow.getByText("ok")).toBeTruthy();
    expect(inRow.getByText("1")).toBeTruthy();
    const link = inRow.getByRole("link", { name: /six times seven/ });
    expect(link.getAttribute("href")).toContain("/traces/");
  });

  it("reads a target's error as an error row, not a failed experiment", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          comparison([
            comparisonRow([
              comparisonRun({
                status: "error",
                outputs_preview: null,
                error_preview: "missing variable inputs.q",
              }),
            ]),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Results" });
    const row = await within(table).findByRole("row", { name: /six times seven/ });
    expect(within(row).getByText("error").className).toContain("text-accent");
    expect(within(row).getByText("missing variable inputs.q").className).toContain("text-accent");
    expect(screen.queryByText("failed")).toBeNull();
  });

  it("reads a pending run as running", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          comparison([
            comparisonRow([
              comparisonRun({ status: "pending", latency_ms: null, outputs_preview: null }),
            ]),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Results" });
    expect(await within(table).findByText("running")).toBeTruthy();
  });

  it("gives each repetition its own line, numbered", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => sdkExperiment({ repetitions: 2 }),
        "POST /experiments/compare": () =>
          comparison([
            comparisonRow([comparisonRun({ run_id: "a" }), comparisonRun({ run_id: "b" })]),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Results" });
    expect(await within(table).findByText("1 of 2")).toBeTruthy();
    expect(within(table).getByText("2 of 2")).toBeTruthy();
  });

  it("says when an input is not available, which is not an empty one", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          comparison([comparisonRow([comparisonRun()], { inputs_preview: null })]),
      }),
    );
    expect(await screen.findByText("not available")).toBeTruthy();
  });

  it("cuts a long preview", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          comparison([comparisonRow([comparisonRun()], { inputs_preview: "x".repeat(2000) })]),
      }),
    );
    const link = await screen.findByRole("link", { name: /^x+ \.\.\.$/ });
    expect(link.textContent?.length).toBeLessThan(210);
    expect(link.getAttribute("title")).toBe(link.textContent);
  });

  it("states that feedback was left out", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          comparison([comparisonRow([comparisonRun()])], { feedback_truncated: true }),
      }),
    );
    expect(await screen.findByText(/feedback was left out/)).toBeTruthy();
  });

  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "POST /experiments/compare": () => new Promise(() => {}) }));
    const results = await screen.findByRole("region", { name: "Results" });
    expect(within(results).getByText("Loading ...")).toBeTruthy();
  });

  it("says results will come while it runs, and that none did once it has ended", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/compare": () => comparison([]),
      }),
    );
    expect(await screen.findByText(/appear here as its runs finish/)).toBeTruthy();
  });

  it("says when there were none", async () => {
    renderApp(PAGE, routes({ "POST /experiments/compare": () => comparison([]) }));
    expect(await screen.findByText("It has no runs of an example.")).toBeTruthy();
  });

  it("shows a failure in place, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : comparison([comparisonRow([comparisonRun()])]),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    const retry = await within(results).findByRole("button", { name: "Try again" });
    expect(screen.getByRole("heading", { name: "nightly run", level: 1 })).toBeTruthy();
    failing = false;
    fireEvent.click(retry);
    expect(await within(results).findByRole("table", { name: "Results" })).toBeTruthy();
  });

  it("keeps rows through a failed refresh and says they may be stale", async () => {
    let failing = false;
    renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : comparison([comparisonRow([comparisonRun()])]),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByRole("table", { name: "Results" });
    failing = true;
    fireEvent.click(within(results).getByRole("button", { name: "Refresh" }));
    expect(await within(results).findByText(/may be out of date/)).toBeTruthy();
    expect(within(results).getByRole("table", { name: "Results" })).toBeTruthy();
  });

  it("sits at the page's gutter, as every table does", async () => {
    renderApp(PAGE, routes());
    const table = await screen.findByRole("table", { name: "Results" });
    expect(table.parentElement?.parentElement?.className).not.toMatch(/\bmx-/);
  });

  it("reads the next page by its cursor, and its rows join the table", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": ({ body }) =>
          (body as { cursor: string | null }).cursor === "page-2"
            ? comparison([
                comparisonRow([comparisonRun({ run_id: "second" })], {
                  example_id: "second-example",
                  inputs_preview: '{"question":"the second page"}',
                }),
              ])
            : comparison([comparisonRow([comparisonRun()])], { next_cursor: "page-2" }),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    expect(await within(results).findByText(/the second page/)).toBeTruthy();
    expect(api.requestsTo("POST /experiments/compare")[1]?.body).toMatchObject({
      cursor: "page-2",
    });
  });

  it("does not ask again for a next page that failed, until Try again", async () => {
    let failing = true;
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /experiments/compare": async ({ body }) => {
          if ((body as { cursor: string | null }).cursor !== "page-2") {
            return comparison([comparisonRow([comparisonRun()])], { next_cursor: "page-2" });
          }
          // Long enough to render as loading, as a real failure is.
          await new Promise((resolve) => setTimeout(resolve, 20));
          return failing
            ? new ApiFailure(500, "internal", "broken")
            : comparison([comparisonRow([comparisonRun({ run_id: "second" })])]);
        },
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    const retry = await within(results).findByRole("button", { name: "Try again" });
    const nextPageReads = () =>
      api
        .requestsTo("POST /experiments/compare")
        .filter((request) => (request.body as { cursor: string | null }).cursor === "page-2")
        .length;
    await act(() => new Promise<void>((resolve) => setTimeout(resolve, 100)));
    expect(nextPageReads()).toBe(1);
    const firstPageReads = api.requestsTo("POST /experiments/compare").length - nextPageReads();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() => expect(nextPageReads()).toBe(2));
    expect(api.requestsTo("POST /experiments/compare").length - nextPageReads()).toBe(
      firstPageReads,
    );
  });

  it("reads the rows again on Refresh, and only then", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "GET /experiments/{experiment_id}": () => runnerExperiment() }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByRole("table", { name: "Results" });
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
    fireEvent.click(within(results).getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2));
  });
});

describe("polling", () => {
  const pollTick = () => act(() => vi.advanceTimersByTimeAsync(5000));
  const startClock = () =>
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
    });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("reads the results once more when a short run ends", async () => {
    startClock();
    let reads = 0;
    let compares = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          reads++ === 0
            ? runnerExperiment()
            : runnerExperiment({
                status: "finished",
                aggregates: aggregates({ run_count: 2, error_count: 0, error_rate: 0 }),
                progress: progress({ state: "finished", pending_runs: 0 }),
              }),
        "POST /experiments/compare": () =>
          compares++ === 0 ? comparison([]) : comparison([comparisonRow([comparisonRun()])]),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByText(/appear here/);
    await pollTick();
    expect(await within(results).findByRole("table", { name: "Results" })).toBeTruthy();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2);
    expect(within(results).queryByText("It has no runs of an example.")).toBeNull();
  });

  it("polls the experiment every 5 s while it runs, and stops once it has ended", async () => {
    startClock();
    let running = true;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          running
            ? runnerExperiment()
            : runnerExperiment({
                status: "finished",
                progress: progress({ state: "finished", pending_runs: 0 }),
              }),
      }),
    );
    await screen.findByRole("region", { name: "Progress" });
    const reads = () => api.requestsTo("GET /experiments/{experiment_id}").length;
    const before = reads();
    await pollTick();
    expect(reads()).toBe(before + 1);
    running = false;
    await pollTick();
    expect(reads()).toBe(before + 2);
    await pollTick();
    await pollTick();
    expect(reads()).toBe(before + 2);
  });

  it("polls empty results while it runs, and stops at the first row", async () => {
    startClock();
    let compares = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/compare": () =>
          compares++ === 0 ? comparison([]) : comparison([comparisonRow([comparisonRun()])]),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByText(/appear here/);
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
    await pollTick();
    expect(await within(results).findByRole("table", { name: "Results" })).toBeTruthy();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2);
    await pollTick();
    await pollTick();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2);
  });

  it("does not poll the results of a run that has ended", async () => {
    startClock();
    const { api } = renderApp(PAGE, routes({ "POST /experiments/compare": () => comparison([]) }));
    await screen.findByText("It has no runs of an example.");
    await pollTick();
    await pollTick();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
  });

  it("stops polling the results on a failure retrying cannot help", async () => {
    startClock();
    let gone = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "POST /experiments/compare": () =>
          gone ? new ApiFailure(404, "not_found", "no such experiment") : comparison([]),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByText(/appear here/);
    gone = true;
    await pollTick();
    await pollTick();
    await pollTick();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2);
  });

  const endingRun = () => {
    let reads = 0;
    return routes({
      "GET /experiments/{experiment_id}": () =>
        reads++ === 0
          ? runnerExperiment()
          : runnerExperiment({
              status: "finished",
              progress: progress({ state: "finished", pending_runs: 0 }),
            }),
    });
  };

  it("hands focus on when polling removes the Cancel run that has it", async () => {
    startClock();
    renderApp(PAGE, endingRun());
    const cancel = await screen.findByRole("button", { name: "Cancel run" });
    cancel.focus();
    expect(document.activeElement).toBe(cancel);
    await pollTick();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Delete" }));
  });

  it("leaves focus alone when polling removes a Cancel run that does not have it", async () => {
    startClock();
    renderApp(PAGE, endingRun());
    await screen.findByRole("button", { name: "Cancel run" });
    await pollTick();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull());
    expect(document.activeElement).toBe(document.body);
  });

  it("hands focus on when a poll ends the run behind its open Cancel dialog", async () => {
    startClock();
    renderApp(PAGE, endingRun());
    fireEvent.click(await screen.findByRole("button", { name: "Cancel run" }));
    const dialog = await screen.findByRole("dialog", { name: "Cancel run" });
    expect(within(dialog).queryByRole("button", { name: "Cancel" })).toBeNull();
    await pollTick();
    await waitFor(() =>
      expect(
        within(document.body).queryAllByRole("button", { name: "Retry failed", hidden: true })
          .length,
      ).toBeGreaterThan(0),
    );
    // A press leaves focus on what was pressed, which fireEvent alone does not do.
    const dismiss = within(dialog).getByRole("button", { name: "Keep running" });
    dismiss.focus();
    fireEvent.click(dismiss);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const deleteButton = screen.getByRole("button", { name: "Delete" });
    expect(document.activeElement).toBe(deleteButton);

    // A later dialog has its button back, so it does not inherit that hand-off.
    fireEvent.click(screen.getByRole("button", { name: "Retry failed" }));
    const retry = await screen.findByRole("dialog", { name: "Retry failed" });
    const keep = within(retry).getByRole("button", { name: "Cancel" });
    keep.focus();
    fireEvent.click(keep);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).not.toBe(deleteButton);
  });

  it("does not read rows again when a run ends with some already shown", async () => {
    startClock();
    let reads = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          reads++ === 0
            ? runnerExperiment()
            : runnerExperiment({
                status: "finished",
                progress: progress({ state: "finished", pending_runs: 0 }),
              }),
      }),
    );
    const results = await screen.findByRole("region", { name: "Results" });
    await within(results).findByRole("table", { name: "Results" });
    await pollTick();
    await pollTick();
    expect(reads).toBeGreaterThan(1);
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
  });
});

describe("reading an experiment", () => {
  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "GET /experiments/{experiment_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says when it is not in this workspace", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          new ApiFailure(404, "not_found", "no such experiment"),
      }),
    );
    expect(await screen.findByText("no such experiment")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All experiments" })).toBeTruthy();
  });

  it("says a poll failed and keeps what it has, with Try again", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
    });
    try {
      let reads = 0;
      renderApp(
        PAGE,
        routes({
          "GET /experiments/{experiment_id}": () =>
            reads++ === 0 ? runnerExperiment() : new ApiFailure(500, "internal", "broken"),
        }),
      );
      await screen.findByRole("region", { name: "Progress" });
      await act(() => vi.advanceTimersByTimeAsync(5000));
      expect(await screen.findByText(/may be out of date/)).toBeTruthy();
      expect(screen.getByRole("heading", { name: "nightly run", level: 1 })).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("hands focus on when Try again on a failed read goes away", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : sdkExperiment(),
      }),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await screen.findByRole("heading", { name: "nightly run", level: 1 });
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("link", { name: "All experiments" })),
    );
  });

  it("shows the id of a dataset it could not read, with Try again", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /datasets/{dataset_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : dataset(),
      }),
    );
    expect(await screen.findByText(DATASET_ID)).toBeTruthy();
    failing = false;
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("link", { name: "golden answers" })).toBeTruthy();
  });

  it("names the credential by its id when it is not listed", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /experiments/{experiment_id}": () => runnerExperiment(),
        "GET /provider-credentials": () => ({ items: [] }),
      }),
    );
    expect(await screen.findByText(CREDENTIAL_ID)).toBeTruthy();
  });
});
