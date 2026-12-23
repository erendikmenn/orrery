import { focusManager } from "@tanstack/react-query";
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

type Feedback = components["schemas"]["Feedback"];
type RunSkeleton = components["schemas"]["RunSkeleton"];

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const id = (last: string) => `00000000-0000-4000-8000-0000000000${last}`;
const ROOT = id("a0");
const PLAN = id("a1");
const SEARCH = id("a2");
const ANSWER = id("a3");
const at = (second: number) => `2026-11-07T11:58:0${second}.000000Z`;

const step = (
  stepId: string,
  name: string,
  depth: number,
  from: number,
  to: number,
  fields: Partial<RunSkeleton> = {},
) =>
  skeleton({
    id: stepId,
    name,
    depth,
    run_type: "chain",
    start_time: at(from),
    end_time: at(to),
    latency_ms: (to - from) * 1000,
    ...fields,
  });

/** An agent that asks its model, searches, and asks its model again. */
const agent = () => [
  step(ROOT, "support-agent", 0, 0, 6),
  step(PLAN, "claude", 1, 0, 2, { run_type: "llm" }),
  step(SEARCH, "web_search", 1, 2, 4, { run_type: "tool" }),
  step(ANSWER, "claude", 1, 4, 6, { run_type: "llm" }),
];

const PREVIEWS: Record<string, { inputs_preview?: string; outputs_preview?: string }> = {
  [ROOT]: { inputs_preview: '{"question":"Why?"}', outputs_preview: '{"answer":"Because."}' },
  [PLAN]: { outputs_preview: '{"output":"search first"}' },
  [SEARCH]: { inputs_preview: '{"query":"why"}', outputs_preview: '{"result":"3 hits"}' },
  [ANSWER]: { outputs_preview: '{"output":"Because."}' },
};

const routes = (runs: RunSkeleton[], extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /traces/{trace_id}": () => ({
      trace_id: TRACE_ID,
      ...ROOTED_TRACE,
      runs,
      run_count: runs.length,
      start_time: at(0),
      end_time: at(6),
    }),
    "GET /runs/{run_id}": (request) => {
      const runId = request.path.split("/").at(-1) as string;
      const known = runs.find((candidate) => candidate.id === runId);
      return {
        ...run({
          id: runId,
          trace_id: TRACE_ID,
          name: known?.name ?? null,
          run_type: known?.run_type ?? null,
          status: known?.status ?? "success",
        }),
        inputs: { offloaded: false, value: { question: "Why?" } },
        outputs: { offloaded: false, value: { answer: "Because." } },
      };
    },
    "POST /runs/query": () => ({
      items: runs.map((item) =>
        run({ id: item.id, trace_id: TRACE_ID, name: item.name, ...PREVIEWS[item.id] }),
      ),
      next_cursor: null,
    }),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    ...extra,
  }) satisfies FakeRoutes;

const flow = () => screen.findByRole("region", { name: "Flow" });
const panel = () => screen.findByRole("complementary", { name: "Step detail" });
const playback = () => screen.getByRole("group", { name: "Playback" });
const press = (name: string, within_: HTMLElement = playback()) =>
  fireEvent.click(within(within_).getByRole("button", { name }));
let restoreSize: () => void;

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
  restoreSize = giveElementsASize(1360, 860);
  focusManager.setFocused(true);
});

afterEach(() => {
  restoreSize();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("whether it is the answer you wanted", () => {
  const verdict = (fields: Partial<Feedback> = {}): Feedback => ({
    id: id("f1"),
    target: "run",
    run_id: ROOT,
    trace_id: TRACE_ID,
    key: "correctness",
    score: 0,
    source_type: "app",
    created_at: "2026-11-07T11:59:00.000000Z",
    modified_at: "2026-11-07T11:59:00.000000Z",
    ...fields,
  });
  const section = async () =>
    within(await panel()).findByRole("region", { name: "Your verdict" }, { timeout: 3000 });
  const ready = async (name: string) => {
    const box = await section();
    await waitFor(() =>
      expect(
        within(box).getByRole("button", { name }).getAttribute("aria-disabled") ?? "false",
      ).toBe("false"),
    );
    return box;
  };

  /** A server that keeps the entries it is sent. */
  const server = (kept: Feedback[]) => {
    const state = { items: kept };
    const extra = {
      "GET /feedback": () => ({ items: state.items, next_cursor: null }),
      "POST /feedback": (request) => {
        const made = verdict(request.body as Partial<Feedback>);
        state.items = [made];
        return made;
      },
      "PATCH /feedback/{feedback_id}": (request) => {
        const made = { ...(state.items[0] as Feedback), ...(request.body as Partial<Feedback>) };
        state.items = [made];
        return made;
      },
      "DELETE /feedback/{feedback_id}": () => {
        state.items = [];
        return undefined as never;
      },
    } satisfies FakeRoutes;
    return extra;
  };

  it("writes a yes at once, and shows it on the answer", async () => {
    const { api } = renderApp(TRACE, routes(agent(), server([])));
    const box = await ready("Yes");
    expect(within(box).getByText("Is this the answer you wanted?")).toBeTruthy();
    fireEvent.click(within(box).getByRole("button", { name: "Yes" }));
    expect(await within(await flow()).findByText("wanted")).toBeTruthy();
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({
      run_id: ROOT,
      trace_id: TRACE_ID,
      key: "correctness",
      score: 1,
      source_type: "app",
    });
    // It is said once, not again in the list of feedback below.
    expect(within(await panel()).getByText("No other feedback on this step.")).toBeTruthy();
  });

  it("writes a no at once, then what was wanted into the same entry", async () => {
    const { api } = renderApp(TRACE, routes(agent(), server([])));
    const box = await ready("No");
    fireEvent.click(within(box).getByRole("button", { name: "No" }));
    const wanted = await within(box).findByLabelText("What did you want instead?");
    await waitFor(() => expect(within(box).getByRole("button", { name: "Save" })).toBeTruthy());
    await waitFor(() => expect(api.requestsTo("GET /feedback").length).toBeGreaterThan(1));
    await ready("No");
    fireEvent.change(wanted, { target: { value: "Because it rained." } });
    fireEvent.change(within(box).getByLabelText("What went wrong? (optional)"), {
      target: { value: "no source" },
    });
    fireEvent.click(within(box).getByRole("button", { name: "Save" }));
    expect(await within(box).findByText("Because it rained.")).toBeTruthy();
    expect(within(box).getByText("no source")).toBeTruthy();
    expect(api.requestsTo("POST /feedback")).toHaveLength(1);
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")[0]?.body).toEqual({
      score: 0,
      correction: "Because it rained.",
      comment: "no source",
    });
    expect(within(await flow()).getByText("not wanted")).toBeTruthy();
  });

  it("changes the mind of an earlier no, and takes it back", async () => {
    const { api } = renderApp(
      TRACE,
      routes(agent(), server([verdict({ correction: "Because it rained." })])),
    );
    const box = await ready("Yes");
    expect(await within(box).findByText("Because it rained.")).toBeTruthy();
    fireEvent.click(within(box).getByRole("button", { name: "Yes" }));
    await waitFor(() => expect(within(box).queryByText("Because it rained.")).toBeNull());
    // An expected answer beside a yes would say two things at once.
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")[0]?.body).toEqual({
      score: 1,
      correction: null,
      comment: null,
    });
    await ready("Clear");
    fireEvent.click(within(box).getByRole("button", { name: "Clear" }));
    await waitFor(() =>
      expect(within(box).getByRole("button", { name: "Yes" }).getAttribute("aria-pressed")).toBe(
        "false",
      ),
    );
    expect(api.requestsTo("DELETE /feedback/{feedback_id}")).toHaveLength(1);
  });

  it("leaves an evaluator's opinion to the list: it is not the reader's", async () => {
    renderApp(TRACE, routes(agent(), server([verdict({ source_type: "model", score: 1 })])));
    const box = await ready("Yes");
    expect(within(box).getByRole("button", { name: "Yes" }).getAttribute("aria-pressed")).toBe(
      "false",
    );
    expect(await within(await panel()).findByText("correctness")).toBeTruthy();
  });

  it("says so when it could not be written, and shows what still stands", async () => {
    renderApp(
      TRACE,
      routes(agent(), { "POST /feedback": () => new ApiFailure(400, "invalid", "not now") }),
    );
    const box = await ready("Yes");
    fireEvent.click(within(box).getByRole("button", { name: "Yes" }));
    expect(await within(box).findByText("not now")).toBeTruthy();
    expect(within(box).getByRole("button", { name: "Yes" }).getAttribute("aria-pressed")).toBe(
      "false",
    );
  });

  it("makes the wanted answer the reference of an example", async () => {
    const example = {
      id: id("aa"),
      dataset_id: id("d1"),
      inputs: { question: "Why?" },
      outputs: { answer: "Because." },
    } as unknown as components["schemas"]["Example"];
    const { api } = renderApp(
      TRACE,
      routes(agent(), {
        ...server([verdict({ correction: "Because it rained." })]),
        "GET /datasets": () => ({
          items: [{ id: id("d1"), name: "golden answers" } as components["schemas"]["Dataset"]],
          next_cursor: null,
        }),
        "POST /datasets/{dataset_id}/examples/from-runs": () => ({
          version: 2,
          as_of: "2026-11-07T11:59:00.000000Z",
          example_ids: [id("aa")],
        }),
        "GET /datasets/{dataset_id}/examples/{example_id}": () => example,
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => example,
      }),
    );
    await ready("Yes");
    const aside = await panel();
    press("Add to dataset", aside);
    await within(aside).findByRole("option", { name: "golden answers" });
    expect(within(aside).getByText(/becomes the reference output/)).toBeTruthy();
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add to dataset" }).at(-1) as HTMLElement,
    );
    await within(aside).findByText("Added to golden answers.");
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0]?.body).toEqual({
      outputs: { answer: "Because it rained." },
    });
  });
});
