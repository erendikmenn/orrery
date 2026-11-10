import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  PROJECT_ID,
  ROOTED_TRACE,
  TRACE_ID,
  WORKSPACE_ID,
  project,
  run,
  skeleton,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const STEP = "00000000-0000-4000-8000-0000000000e1";
const DATASET_ID = "00000000-0000-4000-8000-0000000000d1";
const QUEUE_ID = "00000000-0000-4000-8000-0000000000d2";

const dataset = { id: DATASET_ID, name: "golden answers" };
const queue: components["schemas"]["AnnotationQueue"] = {
  id: QUEUE_ID,
  name: "refund review",
  rubric_items: [],
  reservation_seconds: 600,
  item_counts: { pending: 0, completed: 0, skipped: 0, reserved: 0 },
  created_at: "2026-11-07T11:59:00.000000Z",
  updated_at: "2026-11-07T11:59:00.000000Z",
};

const item: components["schemas"]["AnnotationQueueItem"] = {
  id: "00000000-0000-4000-8000-0000000000d3",
  queue_id: QUEUE_ID,
  target_kind: "run",
  project_id: PROJECT_ID,
  run_id: STEP,
  trace_id: TRACE_ID,
  status: "pending",
  added_at: "2026-11-07T11:59:00.000000Z",
};

const routes = (extra: FakeRoutes = {}, detail: Partial<ReturnType<typeof run>> = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /traces/{trace_id}": () => ({
      trace_id: TRACE_ID,
      ...ROOTED_TRACE,
      runs: [skeleton({ id: STEP, name: "draft_reply" })],
      run_count: 1,
      start_time: "2026-11-07T11:58:00.000000Z",
      end_time: "2026-11-07T11:58:08.000000Z",
    }),
    "GET /runs/{run_id}": () => ({
      ...run({ id: STEP, trace_id: TRACE_ID, name: "draft_reply", ...detail }),
    }),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    "GET /datasets": () => ({
      items: [
        {
          ...dataset,
          data_type: "kv" as const,
          latest_version: 1,
          example_count: 2,
          splits: ["base"],
          created_at: "2026-11-07T11:59:00.000000Z",
          modified_at: "2026-11-07T11:59:00.000000Z",
        },
      ],
      next_cursor: null,
    }),
    "GET /annotation-queues": () => ({
      items: [queue],
      next_cursor: null,
    }),
    ...extra,
  }) satisfies FakeRoutes;

const panel = async () => {
  const aside = await screen.findByRole("complementary", { name: "Step detail" });
  await within(aside).findByText("Actions");
  return aside;
};

let restoreSize: () => void;

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
  restoreSize = giveElementsASize(1360, 860);
});

afterEach(() => {
  restoreSize();
  vi.unstubAllGlobals();
});

describe("the step's actions", () => {
  it("adds the step to a dataset, naming the run and its trace", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "POST /datasets/{dataset_id}/examples/from-runs": () => ({
          version: 2,
          as_of: "2026-11-07T11:59:00.000000Z",
          example_ids: ["00000000-0000-4000-8000-0000000000aa"],
        }),
      }),
    );
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to dataset" }));
    await within(aside).findByRole("option", { name: "golden answers" });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add to dataset" }).at(-1) as HTMLElement,
    );

    await within(aside).findByText("Added to golden answers.");
    const request = api.requestsTo("POST /datasets/{dataset_id}/examples/from-runs")[0];
    expect(request?.path).toContain(DATASET_ID);
    expect(request?.body).toEqual({
      runs: [{ run_id: STEP, trace_id: TRACE_ID }],
      use_outputs_as_reference: true,
    });
  });

  it("adds the step to a review queue", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "POST /annotation-queues/{queue_id}/items": () => ({ items: [item] }),
      }),
    );
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to review queue" }));
    await within(aside).findByRole("option", { name: "refund review" });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add to review queue" }).at(-1) as HTMLElement,
    );

    await within(aside).findByText("Added to refund review.");
    expect(api.requestsTo("POST /annotation-queues/{queue_id}/items")[0]?.body).toEqual({
      run_ids: [STEP],
    });
  });

  it("keeps the form and offers Try again when a write fails", async () => {
    let calls = 0;
    renderApp(
      TRACE,
      routes({
        "POST /annotation-queues/{queue_id}/items": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(503, "busy", "queues busy", { headers: { "retry-after": "1" } })
            : { items: [item] };
        },
      }),
    );
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to review queue" }));
    await within(aside).findByRole("option", { name: "refund review" });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add to review queue" }).at(-1) as HTMLElement,
    );
    await within(aside).findByText("queues busy");
    expect(within(aside).getByRole("option", { name: "refund review" })).toBeTruthy();

    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));

    await within(aside).findByText("Added to refund review.");
  });

  it("says when there is no dataset to add to", async () => {
    renderApp(TRACE, routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }));
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to dataset" }));
    expect(await within(aside).findByText("This workspace has no datasets yet.")).toBeTruthy();
  });

  it("has a way out when there is nothing to choose, and keeps the keyboard's place", async () => {
    renderApp(TRACE, routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }));
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to dataset" }));
    await within(aside).findByText("This workspace has no datasets yet.");
    expect(document.activeElement).not.toBe(document.body);
    expect(aside.contains(document.activeElement)).toBe(true);

    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(aside).getByRole("button", { name: "Add to dataset" }),
      ),
    );
  });

  it("has a way out while the list loads and when it cannot be read", async () => {
    let answer: "wait" | "fail" = "wait";
    renderApp(
      TRACE,
      routes({
        "GET /datasets": () =>
          answer === "wait"
            ? new Promise<never>(() => {})
            : new ApiFailure(500, "internal", "datasets down"),
        "GET /annotation-queues": () => new ApiFailure(500, "internal", "queues down"),
      }),
    );
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to dataset" }));
    await within(aside).findByText("Loading ...");
    expect(within(aside).getByRole("button", { name: "Cancel" })).toBeTruthy();
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));

    answer = "fail";
    fireEvent.click(await within(aside).findByRole("button", { name: "Add to review queue" }));
    await within(aside).findByText("queues down");
    expect(within(aside).getByRole("button", { name: "Cancel" })).toBeTruthy();
    expect(within(aside).getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("does not offer actions on a running step", async () => {
    renderApp(TRACE, routes({}, { status: "pending", end_time: null, latency_ms: null }));
    const aside = await screen.findByRole("complementary", { name: "Step detail" });
    await within(aside).findByRole("heading", { level: 2, name: "draft_reply" });
    await waitFor(() => expect(within(aside).queryByText("Actions")).toBeNull());
    expect(within(aside).queryByRole("button", { name: "Add to dataset" })).toBeNull();
  });

  it("hands the keyboard back to the button that opened the form", async () => {
    renderApp(TRACE, routes());
    const aside = await panel();
    fireEvent.click(within(aside).getByRole("button", { name: "Add to review queue" }));
    await within(aside).findByRole("option", { name: "refund review" });
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(aside).getByRole("button", { name: "Add to review queue" }),
      ),
    );
  });
});
