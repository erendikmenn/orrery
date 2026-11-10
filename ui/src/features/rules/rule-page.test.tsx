import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiError } from "../../api/errors.ts";
import type { components } from "../../api/schema.gen.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import { EVALUATOR_ID, judge, rule } from "../../test/evaluator-fixtures.ts";
import { ApiFailure, type FakeRequest, type FakeRoutes, RawReply } from "../../test/fake-api.ts";
import { PROJECT_ID, WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";
import { evaluatorRulesKey } from "../evaluators/queries.ts";
import { ruleKey, rulesKey, statsPollInterval } from "./queries.ts";
import { errorIsCurrent } from "./rule-page.tsx";

type Stats = components["schemas"]["EvaluatorRuleStats"];
type Backfill = components["schemas"]["RuleBackfill"];

const RULE_ID = "00000000-0000-4000-8000-0000000000d1";
const PAGE = `/w/${WORKSPACE_ID}/rules/${RULE_ID}`;
const EXPERIMENT_ID = "00000000-0000-4000-8000-0000000000f1";

const projectRule = (fields: Parameters<typeof rule>[0] = {}) =>
  rule({ project_id: PROJECT_ID, ...fields });

const stats = (fields: Partial<Stats> = {}): Stats => ({
  rule_id: RULE_ID,
  jobs: { queued: 4, leased: 2, succeeded: 17, failed: 1, cancelled: 3 },
  queued_backfill_jobs: 0,
  runs_scanned: 120,
  jobs_enqueued: 60,
  last_tick_at: "2026-11-01T00:00:10.000000Z",
  watermark: "2026-11-01T00:00:00.000000Z",
  watermark_lag_ms: 8420,
  settle_watermark: "2026-11-01T00:00:00.000000Z",
  last_error: null,
  last_error_at: null,
  last_job_error: null,
  last_job_error_at: null,
  backfill: null,
  ...fields,
});

const running: Backfill = {
  start_time: "2026-10-01T00:00:00.000000Z",
  end_time: "2026-10-02T00:00:00.000000Z",
  status: "running",
  runs_scanned: 500,
  jobs_enqueued: 250,
  started_at: "2026-11-01T00:00:00.000000Z",
  finished_at: null,
};

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /evaluators": () => ({ items: [judge()], next_cursor: null }),
    "GET /evaluators/{evaluator_id}": () => judge(),
    "GET /evaluator-rules": () => ({ items: [projectRule()], next_cursor: null }),
    "GET /evaluator-rules/{rule_id}": () => projectRule(),
    "GET /evaluator-rules/{rule_id}/stats": () => stats(),
    "GET /datasets/{dataset_id}": () => dataset(),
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
  vi.useRealTimers();
});

describe("a rule's page", () => {
  it("names its target and evaluator, with links", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByRole("heading", { name: "score every run" })).toBeTruthy();
    expect((await screen.findByRole("link", { name: "default" })).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/traces`,
    );
    expect((await screen.findByRole("link", { name: "correctness" })).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`,
    );
    expect(screen.getByRole("link", { name: "default" }).className).toContain("min-h-11");
    expect(screen.getByRole("link", { name: "correctness" }).className).toContain("min-h-11");
    expect(screen.getByText("Target: project")).toBeTruthy();
    expect(screen.getByText("0.5")).toBeTruthy();
    expect(screen.getByText("10 s")).toBeTruthy();
  });

  it("links a dataset and an experiment target to their own pages", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          rule({ target_kind: "dataset", dataset_id: DATASET_ID }),
      }),
    );
    expect((await screen.findByRole("link", { name: "golden answers" })).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`,
    );
    expect(screen.getByRole("link", { name: "golden answers" }).className).toContain("min-h-11");
  });

  it("links an experiment target to the experiment", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          rule({ target_kind: "experiment", project_id: EXPERIMENT_ID }),
      }),
    );
    expect((await screen.findByRole("link", { name: "default" })).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/experiments/${EXPERIMENT_ID}`,
    );
    expect(screen.getByRole("link", { name: "default" }).className).toContain("min-h-11");
  });

  it("says a null filter means root runs only", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByText(/No filter: this rule evaluates root runs only/)).toBeTruthy();
  });

  it("shows a stored filter with its numbers as stored", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          new RawReply(
            JSON.stringify(projectRule({ filter: null })).replace(
              '"filter":null',
              '"filter":{"op":"gte","field":"total_tokens","value":12345678901234567890}',
            ),
          ),
      }),
    );
    expect(await screen.findByText(/12345678901234567890/)).toBeTruthy();
  });

  it("says Loading ... first", async () => {
    renderApp(PAGE, routes({ "GET /evaluator-rules/{rule_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says it is gone, with a way back, on a 404", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () => new ApiFailure(404, "not_found", "rule not found"),
      }),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All rules" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/rules`,
    );
  });

  it("says when a target has gone, and still shows the rest", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /projects/{project_id}": () => new ApiFailure(404, "not_found", "project not found"),
      }),
    );
    expect(await screen.findByText("not found")).toBeTruthy();
    expect(screen.getByText(PROJECT_ID)).toBeTruthy();
    expect(await screen.findByRole("link", { name: "correctness" })).toBeTruthy();
  });

  it("shows a target it could not read with its failure, and retries it", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /projects/{project_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : project(),
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("broken");
    expect(alert.textContent).toContain("Request id req-test");
    expect(screen.queryByText("not found")).toBeNull();
    failing = false;
    const retry = within(alert).getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    const link = await screen.findByRole("link", { name: "default" });
    await waitFor(() => expect(document.activeElement).toBe(link));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows an evaluator it may not read as that, not as gone", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => new ApiFailure(403, "forbidden", "not yours"),
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("not yours");
    expect(alert.textContent).toContain("Request id req-test");
    expect(screen.queryByText("not found")).toBeNull();
  });

  it("shows jobs by status, lag and the last scan, and links to its jobs", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByText("Queued")).toBeTruthy();
    const panel = screen.getByRole("region", { name: "Keeping up" });
    for (const [label, value] of [
      ["Queued", "4"],
      ["Running", "2"],
      ["Succeeded", "17"],
      ["Failed", "1"],
      ["Cancelled", "3"],
      ["Runs scanned", "120"],
      ["Jobs enqueued", "60"],
      ["Watermark lag", "8.42 s"],
    ] as const) {
      expect(within(panel).getByText(label).parentElement?.textContent).toContain(value);
    }
    expect(
      within(panel).getByRole("link", { name: "See this rule's jobs" }).getAttribute("href"),
    ).toBe(`/w/${WORKSPACE_ID}/settings/jobs?rule_id=${RULE_ID}`);
  });

  it("marks the last error only while it is current", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            last_error: "clickhouse timed out",
            last_error_at: "2026-11-01T00:00:10.000000Z",
            last_tick_at: "2026-11-01T00:00:10.000000Z",
          }),
      }),
    );
    const block = await screen.findByText("clickhouse timed out");
    expect(block.className).toContain("text-accent");
    expect(block.className).toContain("bg-soft");
  });

  it("keeps a resolved error, in ink, and says later scans have run", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            last_error: "clickhouse timed out",
            last_error_at: "2026-11-01T00:00:01.000000Z",
            last_tick_at: "2026-11-01T00:00:10.000000Z",
          }),
      }),
    );
    const block = await screen.findByText("clickhouse timed out");
    expect(block.className).not.toContain("text-accent");
    expect(screen.getByText(/Later scans have run since/)).toBeTruthy();
  });

  it("speaks a scan error while it is current, and a job's error when it changes", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            last_error: "the store is down",
            last_error_at: "2026-11-01T00:00:10.000000Z",
            last_tick_at: "2026-11-01T00:00:10.000000Z",
            last_job_error: "the worker fell over",
            last_job_error_at: "2026-11-01T00:00:10.000000Z",
          }),
      }),
    );
    const scan = await screen.findByText("the store is down");
    expect(scan.getAttribute("role")).toBe("alert");
    expect(screen.getByText("the worker fell over").closest("output")).not.toBeNull();
    expect(screen.getByText("the worker fell over").getAttribute("role")).toBeNull();
  });

  it("keeps an earlier scan error out of the alerts", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            last_error: "the store is down",
            last_error_at: "2026-11-01T00:00:09.000000Z",
            last_tick_at: "2026-11-01T00:00:10.000000Z",
          }),
      }),
    );
    const scan = await screen.findByText("the store is down");
    expect(scan.getAttribute("role")).toBeNull();
  });

  it("announces a backfill's state as it changes", async () => {
    renderApp(
      PAGE,
      routes({ "GET /evaluator-rules/{rule_id}/stats": () => stats({ backfill: running }) }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });
    expect((await within(panel).findByText("running")).closest("output")).not.toBeNull();
  });

  it("shows the latest failed job's error", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            last_job_error: "the model said no",
            last_job_error_at: "2026-11-01T00:00:10.000000Z",
          }),
      }),
    );
    expect(await screen.findByText("the model said no")).toBeTruthy();
    expect(screen.getByText(/Last job error/)).toBeTruthy();
  });

  it("shows statistics that failed in place, and retries them", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          failing ? new ApiFailure(500, "internal", "broken") : stats(),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Keeping up" });
    await within(panel).findByText(/Request id/);
    failing = false;
    const retry = within(panel).getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    expect(await within(panel).findByText("Queued")).toBeTruthy();
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(panel).getByRole("link", { name: "See this rule's jobs" }),
      ),
    );
  });

  it("hands focus to All rules when a failed read of the rule comes back", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : projectRule(),
      }),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    failing = false;
    retry.focus();
    fireEvent.click(retry);
    await screen.findByRole("heading", { name: "score every run" });
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("link", { name: "All rules" })),
    );
  });

  it("shows a running backfill's progress", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () => stats({ backfill: running }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });
    expect(await within(panel).findByText("running")).toBeTruthy();
    expect(within(panel).getByText("Runs scanned").parentElement?.textContent).toContain("500");
    expect(within(panel).getByText("Jobs enqueued").parentElement?.textContent).toContain("250");
  });

  it("says a done backfill with a reason did not scan the whole range", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({ backfill: { ...running, status: "done", stop_reason: "target_deleted" } }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });

    expect(await within(panel).findByText("stopped early")).toBeTruthy();
    const note = within(panel).getByText(/The range was not fully scanned: its target was deleted/);
    expect(note.className.split(" ")).toContain("text-accent");
    expect(within(panel).queryByText("done")).toBeNull();
  });

  it("does not say so for a done backfill with no reason", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({ backfill: { ...running, status: "done", stop_reason: null } }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });

    expect(await within(panel).findByText("done")).toBeTruthy();
    expect(within(panel).queryByText(/not fully scanned/)).toBeNull();
  });

  it("reads a stop reason it does not know as sent", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({
            backfill: { ...running, status: "done", stop_reason: "operator_cancelled" as never },
          }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });

    expect(
      await within(panel).findByText(/not fully scanned: stopped \(operator_cancelled\)/),
    ).toBeTruthy();
  });

  it("reads a running backfill as running, whatever its reason field holds", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () => stats({ backfill: running }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Backfill" });

    expect(await within(panel).findByText("running")).toBeTruthy();
    expect(within(panel).queryByText(/not fully scanned/)).toBeNull();
  });

  it("says when no backfill has run", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByText(/No backfill has run/)).toBeTruthy();
    expect(screen.getByText(/sees runs received from now on/)).toBeTruthy();
  });

  it("says an experiment rule covers past runs too", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          rule({ target_kind: "experiment", project_id: EXPERIMENT_ID }),
      }),
    );
    expect(await screen.findByText(/every run of its experiment, past and future/)).toBeTruthy();
    expect(screen.queryByText(/sees runs received from now on/)).toBeNull();
  });
});

describe("rule statistics polling", () => {
  const pollTick = () => act(() => vi.advanceTimersByTimeAsync(5000));
  const startClock = (at: string) =>
    vi.useFakeTimers({
      now: new Date(at),
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });

  it("measures its relative times at the latest answer, not when the page opened", async () => {
    startClock("2026-11-01T00:00:20Z");
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({ backfill: { ...running, started_at: "2026-11-01T00:00:15.000000Z" } }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Keeping up" });
    const lastScan = async () =>
      (await within(panel).findByText("Last scan")).parentElement?.textContent;
    expect(await lastScan()).toContain("just now");

    vi.setSystemTime(new Date("2026-11-01T02:00:20Z"));
    await pollTick();
    await waitFor(async () => expect(await lastScan()).toContain("2 h ago"));
    const backfill = screen.getByRole("region", { name: "Backfill" });
    expect(within(backfill).getByText("Started").parentElement?.textContent).toContain("2 h ago");
  });

  it("polls on every 5 s, and stops once the rule is gone", async () => {
    startClock("2026-11-01T00:00:20Z");
    let gone = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          gone ? new ApiFailure(404, "not_found", "no such rule") : stats(),
      }),
    );
    await screen.findByRole("region", { name: "Keeping up" });
    await screen.findByText("Queued");
    const reads = () => api.requestsTo("GET /evaluator-rules/{rule_id}/stats").length;
    const before = reads();
    await pollTick();
    expect(reads()).toBe(before + 1);

    gone = true;
    await pollTick();
    expect(reads()).toBe(before + 2);
    await pollTick();
    await pollTick();
    expect(reads()).toBe(before + 2);
  });

  it("says when a refresh failed, keeps the numbers, and recovers", async () => {
    startClock("2026-11-01T00:00:20Z");
    let failing = false;
    let queued = 4;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : stats({
                jobs: { queued, leased: 2, succeeded: 17, failed: 1, cancelled: 3 },
              }),
      }),
    );
    const panel = await screen.findByRole("region", { name: "Keeping up" });
    await within(panel).findByText("Queued");

    failing = true;
    await pollTick();
    const note = await within(panel).findByText(/may be out of date/);
    expect(note.closest("output")).not.toBeNull();
    expect(within(panel).getByText("Queued").parentElement?.textContent).toContain("4");

    failing = false;
    queued = 9;
    const retry = within(panel).getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() =>
      expect(within(panel).getByText("Queued").parentElement?.textContent).toContain("9"),
    );
    await waitFor(() => expect(within(panel).queryByText(/may be out of date/)).toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(panel).getByRole("link", { name: "See this rule's jobs" }),
      ),
    );
  });

  it("keeps polling through a failure that may pass", () => {
    expect(statsPollInterval(stats(), new ApiError(500, "internal", "broken"))).toBe(5000);
  });

  it("polls every 5 s while a backfill runs", () => {
    expect(
      statsPollInterval(
        stats({
          jobs: { queued: 0, leased: 0, succeeded: 0, failed: 0, cancelled: 0 },
          backfill: running,
        }),
      ),
    ).toBe(5000);
  });

  it("polls while jobs are queued", () => {
    expect(statsPollInterval(stats())).toBe(5000);
  });

  it("stops when nothing is queued and no backfill runs", () => {
    expect(
      statsPollInterval(
        stats({
          jobs: { queued: 0, leased: 3, succeeded: 0, failed: 0, cancelled: 0 },
          backfill: { ...running, status: "done" },
        }),
      ),
    ).toBe(false);
  });

  it("does not poll before the first answer", () => {
    expect(statsPollInterval(undefined)).toBe(false);
  });
});

describe("the current-error check", () => {
  it("is current when the error is the last scan", () => {
    expect(
      errorIsCurrent(
        stats({
          last_error: "x",
          last_error_at: "2026-11-01T00:00:10.000000Z",
          last_tick_at: "2026-11-01T00:00:10.000000Z",
        }),
      ),
    ).toBe(true);
  });

  it("is current when no scan has finished yet", () => {
    expect(
      errorIsCurrent(
        stats({ last_error: "x", last_error_at: "2026-11-01T00:00:10Z", last_tick_at: null }),
      ),
    ).toBe(true);
  });

  it("is not current when a later scan passed it, by microseconds alone", () => {
    expect(
      errorIsCurrent(
        stats({
          last_error: "x",
          last_error_at: "2026-11-01T00:00:10.000001Z",
          last_tick_at: "2026-11-01T00:00:10.000002Z",
        }),
      ),
    ).toBe(false);
  });

  it("is not current when there is no error", () => {
    expect(errorIsCurrent(stats())).toBe(false);
  });
});

describe("backfill", () => {
  async function openDialog() {
    fireEvent.click(await screen.findByRole("button", { name: "Backfill" }));
    return screen.findByRole("dialog", { name: "Backfill" });
  }

  it("states the limits, sends the range and says it started", async () => {
    let body: FakeRequest["body"];
    renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": (request) => {
          body = request.body;
          return projectRule({ backfill: running });
        },
      }),
    );
    const dialog = await openDialog();
    expect(within(dialog).getByText(/At most 400 days, not ending in the future/)).toBeTruthy();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.change(within(dialog).getByLabelText("To"), {
      target: { value: "2026-10-02T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    expect(await screen.findByText("Backfill started.")).toBeTruthy();
    expect(body).toEqual({
      start_time: new Date("2026-10-01T00:00").toISOString(),
      end_time: new Date("2026-10-02T00:00").toISOString(),
    });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("leaves the end out when To is empty", async () => {
    let body: FakeRequest["body"];
    renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": (request) => {
          body = request.body;
          return projectRule();
        },
      }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    await screen.findByText("Backfill started.");
    expect(body).toEqual({ start_time: new Date("2026-10-01T00:00").toISOString() });
  });

  it("needs From, and sends nothing without it", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "POST /evaluator-rules/{rule_id}/backfill": () => projectRule() }),
    );
    const dialog = await openDialog();
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    expect(await within(dialog).findByText("Choose where the range starts.")).toBeTruthy();
    expect(api.requestsTo("POST /evaluator-rules/{rule_id}/backfill")).toHaveLength(0);
  });

  it("refuses a To typed only in part, which the browser reports as empty", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "POST /evaluator-rules/{rule_id}/backfill": () => projectRule() }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    const to = within(dialog).getByLabelText<HTMLInputElement>("To");
    Object.defineProperty(to, "validity", { value: { badInput: true } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    expect(await within(dialog).findByText(/Finish this date/)).toBeTruthy();
    expect(to.getAttribute("aria-invalid")).toBe("true");
    expect(api.requestsTo("POST /evaluator-rules/{rule_id}/backfill")).toHaveLength(0);
  });

  it("marks the field a 400 names", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () =>
          new ApiFailure(400, "invalid_request", "the range may span at most 400 days", {
            details: { field: "start_time" },
          }),
      }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2020-01-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    expect(await within(dialog).findByText("the range may span at most 400 days")).toBeTruthy();
    expect(within(dialog).getByLabelText("From").getAttribute("aria-invalid")).toBe("true");
  });

  it("marks To for a range that ends in the future", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () =>
          new ApiFailure(400, "invalid_request", "must not be in the future", {
            details: { field: "end_time" },
          }),
      }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    expect(await within(dialog).findByText("must not be in the future")).toBeTruthy();
    expect(within(dialog).getByLabelText("To").getAttribute("aria-invalid")).toBe("true");
  });

  it("offers Try again on a server failure, and keeps the range", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () =>
          failing ? new ApiFailure(500, "internal", "broken") : projectRule(),
      }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    await within(dialog).findByText(/Request id/);
    failing = false;
    const again = within(dialog).getAllByRole("button", { name: "Try again" });
    fireEvent.click(again[again.length - 1] as HTMLElement);
    expect(await screen.findByText("Backfill started.")).toBeTruthy();
  });

  it("says a new backfill replaces one that is running", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}/stats": () => stats({ backfill: running }),
      }),
    );
    await screen.findByText("Backfill jobs queued");
    const dialog = await openDialog();
    const warning = within(dialog).getByText(/Starting this one replaces it/);
    expect(dialog.getAttribute("aria-describedby")).toBe(warning.id);
  });

  it("reads the warning from the polled statistics, not the rule it read first", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () => projectRule({ backfill: running }),
        "GET /evaluator-rules/{rule_id}/stats": () =>
          stats({ backfill: { ...running, status: "done" } }),
      }),
    );
    await screen.findByText("done");
    const dialog = await openDialog();
    expect(within(dialog).queryByText(/Starting this one replaces it/)).toBeNull();
  });

  it("reads the rule's list again once it has started", async () => {
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () => projectRule({ backfill: running }),
      }),
    );
    const dialog = await openDialog();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    await screen.findByText("Backfill started.");
    expect(invalidate).toHaveBeenCalledWith({ queryKey: rulesKey(WORKSPACE_ID) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ruleKey(WORKSPACE_ID, RULE_ID) });
  });

  it("starts once however often it is pressed", async () => {
    let answer = () => {};
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () =>
          new Promise((resolve) => {
            answer = () => resolve(projectRule());
          }),
      }),
    );
    const dialog = await openDialog();
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    fireEvent.click(await within(dialog).findByRole("button", { name: "Starting ..." }));
    answer();
    await screen.findByText("Backfill started.");
    expect(api.requestsTo("POST /evaluator-rules/{rule_id}/backfill")).toHaveLength(1);
  });

  it("reads the statistics again once it has started", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /evaluator-rules/{rule_id}/backfill": () => projectRule({ backfill: running }),
      }),
    );
    await screen.findByRole("region", { name: "Keeping up" });
    const dialog = await openDialog();
    const before = api.requestsTo("GET /evaluator-rules/{rule_id}/stats").length;
    fireEvent.change(within(dialog).getByLabelText("From"), {
      target: { value: "2026-10-01T00:00" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Start backfill" }));
    await screen.findByText("Backfill started.");
    await waitFor(() =>
      expect(api.requestsTo("GET /evaluator-rules/{rule_id}/stats").length).toBeGreaterThan(before),
    );
  });
});

describe("editing a rule", () => {
  async function startEditing() {
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    return screen.findByRole("form", { name: "Save" });
  }

  it("starts from the stored rule, and focus moves into the form and back", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          projectRule({
            enabled: false,
            sampling_rate: 0.25,
            grace_seconds: 60,
            filter: { op: "has_tag", tag: "prod" },
          }),
      }),
    );
    await startEditing();
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("score every run");
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
    expect((screen.getByLabelText("Sampling rate") as HTMLInputElement).value).toBe("0.25");
    expect((screen.getByLabelText("Grace period (seconds)") as HTMLInputElement).value).toBe("60");
    expect((screen.getByLabelText("Enabled") as HTMLInputElement).checked).toBe(false);
    expect((screen.getByLabelText("Tag") as HTMLInputElement).value).toBe("prod");
    await screen.findByRole("option", { name: "correctness" });
    expect((screen.getByLabelText("Evaluator") as HTMLSelectElement).value).toBe(EVALUATOR_ID);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    const edit = await screen.findByRole("button", { name: "Edit" });
    await waitFor(() => expect(document.activeElement).toBe(edit));
  });

  it("says what a change does to scans", async () => {
    renderApp(PAGE, routes());
    await startEditing();
    expect(screen.getByText(/start scans at the present/)).toBeTruthy();
  });

  it("saves with PUT, says so, and goes back to the page", async () => {
    let body: FakeRequest["body"];
    const { api } = renderApp(
      PAGE,
      routes({
        "PUT /evaluator-rules/{rule_id}": (request) => {
          body = request.body;
          return projectRule({ name: "renamed" });
        },
      }),
    );
    await startEditing();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "renamed" } });
    fireEvent.change(screen.getByLabelText("Sampling rate"), { target: { value: "0.1" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Saved.")).toBeTruthy();
    expect(body).toMatchObject({
      name: "renamed",
      sampling_rate: 0.1,
      project_id: PROJECT_ID,
      evaluator_id: EVALUATOR_ID,
    });
    await waitFor(() =>
      expect(api.requestsTo("GET /evaluator-rules/{rule_id}").length).toBeGreaterThanOrEqual(2),
    );
  });

  it("forgets a refused save when editing starts again", async () => {
    renderApp(
      PAGE,
      routes({
        "PUT /evaluator-rules/{rule_id}": () =>
          new ApiFailure(400, "invalid_request", "that name is taken", {
            details: { field: "name" },
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    await screen.findByLabelText("Name");
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText("that name is taken");

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    await screen.findByLabelText("Name");
    expect(screen.queryByText("that name is taken")).toBeNull();
  });

  it("refuses a cleared sampling rate, so a sampled rule cannot go to every run", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "PUT /evaluator-rules/{rule_id}": () => projectRule() }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const field = await screen.findByLabelText("Sampling rate");
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(field, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Enter a number.")).toBeTruthy();
    expect(api.requestsTo("PUT /evaluator-rules/{rule_id}")).toHaveLength(0);
  });

  it("keeps a stored filter it cannot show, with its numbers as stored", async () => {
    const stored =
      '{"op":"not","filter":{"op":"gte","field":"total_tokens","value":12345678901234567890}}';
    let raw: string | undefined;
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          new RawReply(
            JSON.stringify(projectRule({ filter: null })).replace(
              '"filter":null',
              `"filter":${stored}`,
            ),
          ),
        "PUT /evaluator-rules/{rule_id}": (request) => {
          raw = request.rawBody;
          return projectRule();
        },
      }),
    );
    await startEditing();
    expect(await screen.findByText(/cannot show it/)).toBeTruthy();
    expect(screen.queryByLabelText("Tag")).toBeNull();
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText("Saved.");
    expect(raw).toContain(stored);
  });

  it("offers to replace that filter with fields, and focus moves to them", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          projectRule({ filter: { op: "or", filters: [{ op: "has_tag", tag: "a" }] } }),
      }),
    );
    await startEditing();
    fireEvent.click(await screen.findByRole("button", { name: "Replace it with fields" }));
    const runType = await screen.findByLabelText("Run type");
    await waitFor(() => expect(document.activeElement).toBe(runType));
    expect(screen.queryByText(/cannot show it/)).toBeNull();
  });

  it("does not offer to edit a target it does not know, and still shows the rule", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules/{rule_id}": () =>
          projectRule({ target_kind: "future_kind" as never }),
      }),
    );
    expect(await screen.findByText("Target: future_kind")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
  });
});

describe("deleting a rule", () => {
  it("says what goes, and returns to the list", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "DELETE /evaluator-rules/{rule_id}": () => undefined }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete rule" });
    expect(within(dialog).getByText(/queued jobs are cancelled/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete rule" }));
    await screen.findByRole("heading", { name: "Rules" });
    await waitFor(() => expect(api.requestsTo("GET /evaluator-rules").length).toBeGreaterThan(0));
    expect(api.requestsTo("DELETE /evaluator-rules/{rule_id}")).toHaveLength(1);
  });

  it("keeps the dialog open and says why a delete failed", async () => {
    renderApp(
      PAGE,
      routes({
        "DELETE /evaluator-rules/{rule_id}": () => new ApiFailure(500, "internal", "broken"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete rule" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete rule" }));
    expect(await within(dialog).findByText("broken")).toBeTruthy();
  });
});

describe("after a delete", () => {
  it("reads the lists again and forgets the rule", async () => {
    const { queryClient } = renderApp(
      PAGE,
      routes({ "DELETE /evaluator-rules/{rule_id}": () => undefined }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete rule" });
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete rule" }));
    await screen.findByRole("heading", { name: "Rules" });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: rulesKey(WORKSPACE_ID) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: evaluatorRulesKey(WORKSPACE_ID) });
    expect(queryClient.getQueryState(ruleKey(WORKSPACE_ID, RULE_ID))).toBeUndefined();
  });
});

describe("after a create", () => {
  it("reads the lists again, and opens the new rule", async () => {
    let created = false;
    const { queryClient } = renderApp(
      `/w/${WORKSPACE_ID}/rules?create=true&evaluator=${EVALUATOR_ID}`,
      routes({
        "GET /evaluator-rules": () => ({ items: created ? [rule()] : [], next_cursor: null }),
        "POST /evaluator-rules": () => {
          created = true;
          return rule();
        },
      }),
    );
    await screen.findByRole("form", { name: "Create rule" });
    await screen.findByRole("option", { name: "correctness" });
    fireEvent.change(await screen.findByLabelText("Project"), { target: { value: PROJECT_ID } });
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    fireEvent.click(screen.getByRole("button", { name: "Create rule" }));
    await screen.findByRole("heading", { name: "score every run" });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: rulesKey(WORKSPACE_ID) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: evaluatorRulesKey(WORKSPACE_ID) });

    fireEvent.click(screen.getByRole("link", { name: "All rules" }));
    await screen.findByRole("heading", { name: "Rules" });
    expect(await screen.findByRole("row", { name: /score every run/ })).toBeTruthy();
  });
});
