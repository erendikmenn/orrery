import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import { credential, EVALUATOR_ID, judge, rule } from "../../test/evaluator-fixtures.ts";
import { ApiFailure, type FakeRequest, type FakeRoutes } from "../../test/fake-api.ts";
import { PROJECT_ID, WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/rules`;
const CREATE = `${PAGE}?create=true`;
const RULE_ID = "00000000-0000-4000-8000-0000000000d1";
const EXPERIMENT_ID = "00000000-0000-4000-8000-0000000000f1";

const stats = (): components["schemas"]["EvaluatorRuleStats"] => ({
  rule_id: RULE_ID,
  jobs: { queued: 0, leased: 0, succeeded: 0, failed: 0, cancelled: 0 },
  queued_backfill_jobs: 0,
  runs_scanned: 0,
  jobs_enqueued: 0,
  last_tick_at: null,
  watermark: "2026-11-01T00:00:00.000000Z",
  watermark_lag_ms: 0,
  settle_watermark: "2026-11-01T00:00:00.000000Z",
  last_error: null,
  last_error_at: null,
  last_job_error: null,
  last_job_error_at: null,
  backfill: null,
});

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /provider-credentials": () => ({ items: [credential()] }),
    "GET /evaluators": () => ({ items: [judge()], next_cursor: null }),
    "GET /evaluator-rules": () => ({ items: [rule()], next_cursor: null }),
    "GET /evaluator-rules/{rule_id}": () => rule(),
    "GET /evaluator-rules/{rule_id}/stats": () => stats(),
    "GET /evaluators/{evaluator_id}": () => judge(),
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /experiments": () => ({
      items: [{ id: EXPERIMENT_ID, name: "nightly run" } as never],
      next_cursor: null,
    }),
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

describe("the rules list", () => {
  it("shows target, sampling, state and backfill, and links to the rule", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () => ({
          items: [
            rule({
              enabled: false,
              target_kind: "dataset",
              backfill: {
                start_time: "2026-10-01T00:00:00Z",
                end_time: "2026-10-02T00:00:00Z",
                status: "running",
                runs_scanned: 1,
                jobs_enqueued: 1,
                started_at: "2026-11-01T00:00:00Z",
                finished_at: null,
              },
            }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const row = await screen.findByRole("row", { name: /score every run/ });
    expect(within(row).getByText("dataset")).toBeTruthy();
    expect(within(row).getByText("0.5")).toBeTruthy();
    expect(within(row).getByText("off")).toBeTruthy();
    expect(within(row).getByText("running")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "score every run" }).getAttribute("href")).toBe(
      `${PAGE}/${RULE_ID}`,
    );
  });

  it("puts a sampling rate too long for its column in a tooltip", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () => ({
          items: [rule({ sampling_rate: 0.123456789012 })],
          next_cursor: null,
        }),
      }),
    );
    const value = await screen.findByText("0.123456789012");
    expect(value.closest("[title]")?.getAttribute("title")).toBe("0.123456789012");
  });

  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "GET /evaluator-rules": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("offers to create the first rule from an evaluator", async () => {
    renderApp(PAGE, routes({ "GET /evaluator-rules": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText("No rules yet")).toBeTruthy();
    expect(
      (await screen.findByRole("link", { name: "Create a rule from an evaluator" })).getAttribute(
        "href",
      ),
    ).toBe(CREATE);
  });

  it("says a rule needs an evaluator first when there is none", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () => ({ items: [], next_cursor: null }),
        "GET /evaluators": () => ({ items: [], next_cursor: null }),
      }),
    );
    expect(await screen.findByText(/It needs an evaluator first/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "New evaluator" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/evaluators/new`,
    );
  });

  it("shows an error with its request id, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [rule()], next_cursor: null },
      }),
    );
    expect(await screen.findByText(/Request id/)).toBeTruthy();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("row", { name: /score every run/ })).toBeTruthy();
  });

  it("keeps the rows when a next page fails, and says they may be stale", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": ({ query }) =>
          query.has("cursor")
            ? new Promise((resolve) => {
                setTimeout(() => resolve(new ApiFailure(500, "internal", "broken")), 5);
              })
            : { items: [rule()], next_cursor: "page-2" },
      }),
    );
    const note = await screen.findByText(/may be out of date/);
    expect(note.closest("output")?.parentElement?.closest("output")).not.toBeNull();
    expect(screen.getByRole("row", { name: /score every run/ })).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo("GET /evaluator-rules")).toHaveLength(2);
  });

  it("retries a failed next page as that next page", async () => {
    let failing = true;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": ({ query }) => {
          if (!query.has("cursor")) {
            return { items: [rule()], next_cursor: "page-2" };
          }
          return failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [rule({ id: "r-2", name: "second rule" })], next_cursor: null };
        },
      }),
    );
    await screen.findByText(/may be out of date/);
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByRole("row", { name: /second rule/ });
    const reads = api.requestsTo("GET /evaluator-rules");
    expect(reads.filter((read) => !read.query.has("cursor"))).toHaveLength(1);
    expect(reads.filter((read) => read.query.get("cursor") === "page-2")).toHaveLength(2);
  });

  it("reads 50 at a time and asks for the next page by its cursor", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": ({ query }) =>
          query.has("cursor")
            ? { items: [rule({ id: EXPERIMENT_ID, name: "second page" })], next_cursor: null }
            : { items: [rule()], next_cursor: "page-2" },
      }),
    );
    await screen.findByRole("row", { name: /second page/ });
    const requests = api.requestsTo("GET /evaluator-rules");
    expect(requests[0]?.query.get("limit")).toBe("50");
    expect(requests[1]?.query.get("cursor")).toBe("page-2");
  });
});

describe("focus after a retry", () => {
  it("moves to New rule when the list comes back", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [rule()], next_cursor: null },
      }),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    failing = false;
    retry.focus();
    fireEvent.click(retry);
    await screen.findByRole("row", { name: /score every run/ });
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("link", { name: "New rule" })),
    );
  });
});

describe("a retry that fails again", () => {
  it("leaves focus on the Try again that is still there", async () => {
    let page2Reads = 0;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": ({ query }) => {
          if (!query.has("cursor")) {
            return { items: [rule()], next_cursor: "page-2" };
          }
          page2Reads += 1;
          return new ApiFailure(500, "internal", "broken");
        },
      }),
    );
    await screen.findByText(/may be out of date/);
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() => expect(page2Reads).toBe(2));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Try again" }));
  });
});

describe("the links that reach rules", () => {
  it("an evaluator with no rule offers one made from it", async () => {
    renderApp(
      `/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`,
      routes({ "GET /evaluator-rules": () => ({ items: [], next_cursor: null }) }),
    );
    const link = await screen.findByRole("link", { name: "Create a rule" });
    expect(link.getAttribute("href")).toBe(`${CREATE}&evaluator=${EVALUATOR_ID}`);
  });

  it("the evaluators list links to the rules, which have no place in the sidebar", async () => {
    renderApp(`/w/${WORKSPACE_ID}/evaluators`, routes());
    expect((await screen.findByRole("link", { name: "Rules" })).getAttribute("href")).toBe(PAGE);
  });
});

describe("the create form", () => {
  async function form() {
    return screen.findByRole("form", { name: "Create rule" });
  }

  it("opens from the list, and hands focus to the name and back", async () => {
    renderApp(PAGE, routes());
    const open = await screen.findByRole("link", { name: "New rule" });
    await screen.findByRole("row", { name: /score every run/ });
    fireEvent.click(open);
    await form();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Name")));

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    const back = await screen.findByRole("link", { name: "New rule" });
    await waitFor(() => expect(document.activeElement).toBe(back));
  });

  it("hands focus to New rule when All rules closes the form", async () => {
    renderApp(CREATE, routes());
    await form();
    const all = screen.getByRole("link", { name: "All rules" });
    all.focus();
    fireEvent.click(all);
    const back = await screen.findByRole("link", { name: "New rule" });
    await waitFor(() => expect(document.activeElement).toBe(back));
  });

  it("explains what a rule sees and what no filter means", async () => {
    renderApp(CREATE, routes());
    await form();
    expect(screen.getByText(/sees runs received from now on/)).toBeTruthy();
    expect(screen.getByText(/at most 400 days, not ending in the future/)).toBeTruthy();
    expect(screen.getByText(/root runs only/)).toBeTruthy();
    expect(screen.queryByLabelText("Search")).toBeNull();
  });

  it("does not tell an experiment rule it only sees new runs", async () => {
    renderApp(CREATE, routes());
    await form();
    fireEvent.change(screen.getByLabelText("Target"), { target: { value: "experiment" } });
    expect(await screen.findByText(/Every run of one experiment, past and future/)).toBeTruthy();
    expect(screen.queryByText(/sees runs received from now on/)).toBeNull();
    fireEvent.change(screen.getByLabelText("Target"), { target: { value: "dataset" } });
    expect(await screen.findByText(/sees runs received from now on/)).toBeTruthy();
  });

  it("creates a project rule with the filter fields and opens it", async () => {
    let body: FakeRequest["body"];
    const { router } = renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": (request) => {
          body = request.body;
          return rule();
        },
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    expect((screen.getByLabelText("Evaluator") as HTMLSelectElement).value).toBe(EVALUATOR_ID);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "  my rule " } });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.change(screen.getByLabelText("Sampling rate"), { target: { value: "0.25" } });
    fireEvent.change(screen.getByLabelText("Grace period (seconds)"), { target: { value: "30" } });
    fireEvent.change(screen.getByLabelText("Tag"), { target: { value: "prod" } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));

    await waitFor(() => expect(router.state.location.pathname).toBe(`${PAGE}/${RULE_ID}`));
    expect(body).toEqual({
      name: "my rule",
      evaluator_id: EVALUATOR_ID,
      enabled: true,
      target_kind: "project",
      project_id: PROJECT_ID,
      dataset_id: null,
      filter: { op: "has_tag", tag: "prod" },
      sampling_rate: 0.25,
      grace_seconds: 30,
    });
  });

  it("sends a null filter when no field is set", async () => {
    let body: FakeRequest["body"];
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": (request) => {
          body = request.body;
          return rule();
        },
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await waitFor(() => expect(body).toBeDefined());
    expect((body as { filter: unknown }).filter).toBeNull();
  });

  it("reaches a dataset and an experiment through their own picks", async () => {
    let bodies: FakeRequest["body"][] = [];
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": (request) => {
          bodies = [...bodies, request.body];
          return new ApiFailure(400, "invalid_request", "stop here", {
            details: { field: "name" },
          });
        },
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });

    fireEvent.change(screen.getByLabelText("Target"), { target: { value: "dataset" } });
    fireEvent.change(await screen.findByLabelText("Dataset"), { target: { value: DATASET_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toMatchObject({
      target_kind: "dataset",
      dataset_id: DATASET_ID,
      project_id: null,
    });

    fireEvent.change(screen.getByLabelText("Target"), { target: { value: "experiment" } });
    fireEvent.change(await screen.findByLabelText("Experiment"), {
      target: { value: EXPERIMENT_ID },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await waitFor(() => expect(bodies).toHaveLength(2));
    expect(bodies[1]).toMatchObject({
      target_kind: "experiment",
      project_id: EXPERIMENT_ID,
      dataset_id: null,
    });
  });

  it("asks for a pick not made, and sends nothing", async () => {
    const { api } = renderApp(CREATE, routes({ "POST /evaluator-rules": () => rule() }));
    await form();
    await screen.findByLabelText("Evaluator");
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    expect(await screen.findByText("Choose an evaluator.")).toBeTruthy();
    expect(screen.getByText("Choose a project.")).toBeTruthy();
    expect(api.requestsTo("POST /evaluator-rules")).toHaveLength(0);
  });

  it("marks the field a 400 names, with its request id, and keeps what was typed", async () => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () =>
          new ApiFailure(400, "invalid_request", "must be 0 to 1", {
            details: { field: "sampling_rate" },
          }),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.change(screen.getByLabelText("Sampling rate"), { target: { value: "2" } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));

    expect(await screen.findByText("must be 0 to 1")).toBeTruthy();
    expect(screen.getByLabelText("Sampling rate").getAttribute("aria-invalid")).toBe("true");
    expect((screen.getByLabelText("Sampling rate") as HTMLInputElement).value).toBe("2");
    expect(screen.getByText(/Request id/)).toBeTruthy();
  });

  it("refuses a number typed only in part, which the browser reports as empty", async () => {
    const { api } = renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({ "POST /evaluator-rules": () => rule() }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    const tokens = screen.getByLabelText<HTMLInputElement>("Tokens at least");
    Object.defineProperty(tokens, "validity", { value: { badInput: true, valid: false } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    const filter = screen.getByRole("region", { name: "Filter" });
    const alert = await within(filter).findByRole("alert");
    expect(alert.textContent).toBe("Tokens at least: enter a number of 0 or more.");
    expect(api.requestsTo("POST /evaluator-rules")).toHaveLength(0);
  });

  it("refuses a negative cost, as the panel's own form does", async () => {
    const { api } = renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({ "POST /evaluator-rules": () => rule() }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.change(screen.getByLabelText("Cost at least ($)"), { target: { value: "-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    expect(await screen.findByText("Cost at least ($): enter a number of 0 or more.")).toBeTruthy();
    expect(api.requestsTo("POST /evaluator-rules")).toHaveLength(0);
  });

  it("takes a negative feedback score, which has no minimum", async () => {
    let body: FakeRequest["body"];
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": (request) => {
          body = request.body;
          return rule();
        },
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.change(screen.getByLabelText("Feedback key"), { target: { value: "k" } });
    fireEvent.change(screen.getByLabelText("Feedback score at least"), { target: { value: "-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await waitFor(() => expect(body).toBeDefined());
    expect((body as { filter: unknown }).filter).toEqual({
      op: "feedback",
      key: "k",
      score_op: "gte",
      score: -1,
    });
  });

  it("forgets a refused create when the form closes", async () => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () =>
          new ApiFailure(400, "invalid_request", "must be 1 to 256 bytes", {
            details: { field: "name" },
          }),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await screen.findByText("must be 1 to 256 bytes");

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(await screen.findByRole("link", { name: "New rule" }));
    await form();
    expect(screen.queryByText("must be 1 to 256 bytes")).toBeNull();
    expect(screen.getByLabelText("Name").getAttribute("aria-invalid")).toBeNull();
  });

  it("shows a refused filter's reason above the filter", async () => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () =>
          new ApiFailure(400, "invalid_request", "rules cannot use full-text search", {
            details: { field: "filter" },
          }),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    const filter = screen.getByRole("region", { name: "Filter" });
    expect(await within(filter).findByText("rules cannot use full-text search")).toBeTruthy();
  });

  it.each([
    ["evaluator not found", "Evaluator"],
    ["project not found", "Project"],
  ])("marks the pick that a 404 says is gone: %s", async (message, label) => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () => new ApiFailure(404, "not_found", message),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    expect(await screen.findByText(message)).toBeTruthy();
    await waitFor(() =>
      expect(screen.getByLabelText(label).getAttribute("aria-invalid")).toBe("true"),
    );
  });

  it("marks a dataset that a 404 says is gone", async () => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () => new ApiFailure(404, "not_found", "dataset not found"),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(screen.getByLabelText("Target"), { target: { value: "dataset" } });
    fireEvent.change(await screen.findByLabelText("Dataset"), { target: { value: DATASET_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    expect(await screen.findByText("dataset not found")).toBeTruthy();
    expect(screen.getByLabelText("Dataset").getAttribute("aria-invalid")).toBe("true");
  });

  it("says when no evaluator exists, and links to making one", async () => {
    renderApp(CREATE, routes({ "GET /evaluators": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText(/A rule runs an evaluator, and this workspace/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "New evaluator" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/evaluators/new`,
    );
  });

  it("reads more options on demand, and hands focus on when the button goes away", async () => {
    const { api } = renderApp(
      CREATE,
      routes({
        "GET /evaluators": ({ query }) =>
          query.has("cursor")
            ? { items: [judge({ id: DATASET_ID, name: "second" })], next_cursor: null }
            : { items: [judge()], next_cursor: "page-2" },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Load more evaluators" }));
    await screen.findByRole("option", { name: "second" });
    expect(api.requestsTo("GET /evaluators")[1]?.query.get("cursor")).toBe("page-2");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Evaluator")));
  });

  it("says so when a next page of options fails, and Load more retries it", async () => {
    let failing = true;
    const { api } = renderApp(
      CREATE,
      routes({
        "GET /evaluators": ({ query }) => {
          if (!query.has("cursor")) {
            return { items: [judge()], next_cursor: "page-2" };
          }
          return failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [judge({ id: DATASET_ID, name: "second" })], next_cursor: null };
        },
      }),
    );
    const more = await screen.findByRole("button", { name: "Load more evaluators" });
    fireEvent.click(more);
    expect(await screen.findByText("What is shown may be out of date.")).toBeTruthy();
    expect(screen.getByText("req-test").closest("output")).not.toBeNull();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Load more evaluators" }));
    await screen.findByRole("option", { name: "second" });
    expect(api.requestsTo("GET /evaluators")[2]?.query.get("cursor")).toBe("page-2");
    expect(screen.queryByText("What is shown may be out of date.")).toBeNull();
  });

  it("says a picker is loading in the standard way, in a live region that was there", async () => {
    let answer = () => {};
    renderApp(
      CREATE,
      routes({
        "GET /evaluators": () =>
          new Promise((resolve) => {
            answer = () => resolve({ items: [], next_cursor: null });
          }),
      }),
    );
    const note = await screen.findByText("Loading evaluators ...");
    expect(note.closest("output")?.parentElement?.closest("output")).not.toBeNull();
    answer();
    expect(await screen.findByText(/A rule runs an evaluator/)).toBeTruthy();
    expect(screen.queryByText("Loading evaluators ...")).toBeNull();
  });

  it("reads only tracing projects as options", async () => {
    const { api } = renderApp(CREATE, routes());
    await screen.findByLabelText("Project");
    const reads = api.requestsTo("GET /projects");
    expect(reads.at(-1)?.query.get("kind")).toBe("tracing");
  });

  it.each<[string, string, keyof FakeRoutes, string]>([
    ["project", "Project", "GET /projects", "default"],
    ["dataset", "Dataset", "GET /datasets", "golden answers"],
    ["experiment", "Experiment", "GET /experiments", "nightly run"],
  ])("reads a next page of %s options by its cursor", async (kind, label, route, name) => {
    const { api } = renderApp(
      CREATE,
      routes({
        [route]: ({ query }: FakeRequest) =>
          query.get("cursor") === "page-2"
            ? { items: [{ id: DATASET_ID, name: "second" }], next_cursor: null }
            : { items: [{ id: EXPERIMENT_ID, name }], next_cursor: "page-2" },
      } as FakeRoutes),
    );
    await form();
    fireEvent.change(screen.getByLabelText("Target"), { target: { value: kind } });
    await screen.findByLabelText(label);
    fireEvent.click(
      await screen.findByRole("button", { name: `Load more ${label.toLowerCase()}s` }),
    );
    await screen.findByRole("option", { name: "second" });
    expect(api.requestsTo(route).some((read) => read.query.get("cursor") === "page-2")).toBe(true);
  });

  it("marks a refusal deep inside the filter there too", async () => {
    renderApp(
      `${CREATE}&evaluator=${EVALUATOR_ID}`,
      routes({
        "POST /evaluator-rules": () =>
          new ApiFailure(400, "invalid_request", "this field does not exist", {
            details: { field: "filter.filters[1].field" },
          }),
      }),
    );
    await form();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    const filter = screen.getByRole("region", { name: "Filter" });
    expect(await within(filter).findByText("this field does not exist")).toBeTruthy();
  });

  it("shows a picker's failure where the picker would be, and retries it", async () => {
    let failing = true;
    renderApp(
      CREATE,
      routes({
        "GET /evaluators": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [judge()], next_cursor: null },
      }),
    );
    await screen.findByText(/Request id/);
    failing = false;
    const retry = screen.getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    expect(await screen.findByRole("option", { name: "correctness" })).toBeTruthy();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Evaluator")));
  });

  it("hands focus to the new Try again when a picker fails again", async () => {
    renderApp(
      CREATE,
      routes({ "GET /evaluators": () => new ApiFailure(500, "internal", "broken") }),
    );
    await screen.findByText(/Request id/);
    const retry = screen.getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() => expect(document.activeElement?.textContent).toBe("Try again"));
    expect(document.activeElement).not.toBe(document.body);
  });
});
