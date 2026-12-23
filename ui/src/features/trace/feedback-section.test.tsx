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

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const STEP = "00000000-0000-4000-8000-0000000000e1";
const OTHER_STEP = "00000000-0000-4000-8000-0000000000e2";
const FEEDBACK_ID = "00000000-0000-4000-8000-0000000000f1";

const entry = (fields: Partial<Feedback> = {}): Feedback => ({
  id: FEEDBACK_ID,
  target: "run",
  run_id: STEP,
  trace_id: TRACE_ID,
  key: "helpfulness",
  score: 0,
  comment: "the reply states a policy the agent never received",
  source_type: "app",
  created_at: "2026-11-07T11:59:00.000000Z",
  modified_at: "2026-11-07T11:59:00.000000Z",
  ...fields,
});

const routes = (extra: FakeRoutes = {}) =>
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
      ...run({ id: STEP, trace_id: TRACE_ID, name: "draft_reply" }),
      inputs: { offloaded: false, value: 1 },
    }),
    "GET /feedback": () => ({ items: [entry()], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    ...extra,
  }) satisfies FakeRoutes;

const panel = async () => {
  const aside = await screen.findByRole("complementary", { name: "Step detail" });
  await within(aside).findByText("Feedback");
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

describe("feedback on a step", () => {
  it("lists the step's feedback, read once for the trace", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "GET /feedback": () => ({
          items: [
            entry(),
            entry({
              id: "00000000-0000-4000-8000-0000000000f2",
              run_id: OTHER_STEP,
              key: "other-step",
            }),
          ],
          next_cursor: null,
        }),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    expect(within(aside).queryByText("other-step")).toBeNull();
    expect(
      within(aside).getByText("the reply states a policy the agent never received"),
    ).toBeTruthy();
    expect(api.requestsTo("GET /feedback")).toHaveLength(1);
    expect(api.requestsTo("GET /feedback")[0]?.query.get("trace_id")).toBe(TRACE_ID);
  });

  it("links a model entry to its evaluator's run", async () => {
    const evaluatorRun = "00000000-0000-4000-8000-0000000000e9";
    renderApp(
      TRACE,
      routes({
        "GET /feedback": () => ({
          items: [entry({ source_type: "model", source_run_id: evaluatorRun })],
          next_cursor: null,
        }),
      }),
    );
    const aside = await panel();
    const link = await within(aside).findByRole("link", { name: "Open the evaluator's run" });
    expect(link.getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/${evaluatorRun}?step=${evaluatorRun}`,
    );
  });

  it("says when a step has none", async () => {
    renderApp(TRACE, routes({ "GET /feedback": () => ({ items: [], next_cursor: null }) }));
    const aside = await panel();
    expect(await within(aside).findByText("No feedback on this step.")).toBeTruthy();
  });

  it("does not say a step has none while more pages are unread", async () => {
    renderApp(
      TRACE,
      routes({
        "GET /feedback": (request) =>
          request.query.get("cursor")
            ? { items: [entry({ key: "second-page" })], next_cursor: null }
            : { items: [entry({ run_id: OTHER_STEP, key: "elsewhere" })], next_cursor: "c1" },
      }),
    );
    const aside = await panel();
    await within(aside).findByRole("button", { name: "Load more feedback" });
    expect(within(aside).queryByText("No feedback on this step.")).toBeNull();
    expect(within(aside).getByText("None on this step in what has been read so far.")).toBeTruthy();

    fireEvent.click(within(aside).getByRole("button", { name: "Load more feedback" }));

    await within(aside).findByText("second-page");
    expect(within(aside).queryByText(/None on this step/)).toBeNull();
  });

  it("keeps the panel when feedback cannot be read, and offers a retry", async () => {
    // The flow and the panel each read it when they open, so it stays down until Try again.
    let down = true;
    renderApp(
      TRACE,
      routes({
        "GET /feedback": () =>
          down
            ? new ApiFailure(500, "internal", "feedback down")
            : { items: [entry()], next_cursor: null },
      }),
    );
    const aside = await panel();
    await within(aside).findByText("feedback down");
    expect(within(aside).getByRole("heading", { level: 2 })).toBeTruthy();
    down = false;
    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));
    expect(await within(aside).findByText("helpfulness")).toBeTruthy();
  });

  it("loads more feedback on request", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "GET /feedback": (request) =>
          request.query.get("cursor")
            ? {
                items: [entry({ id: "00000000-0000-4000-8000-0000000000f3", key: "second-page" })],
                next_cursor: null,
              }
            : { items: [], next_cursor: "c1" },
      }),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Load more feedback" }));
    await within(aside).findByText("second-page");
    expect(api.requestsTo("GET /feedback")).toHaveLength(2);
  });

  it("adds feedback with the app source, the run and the trace", async () => {
    let created: Feedback | undefined;
    const { api } = renderApp(
      TRACE,
      routes({
        "POST /feedback": (request) => {
          created = entry({ ...(request.body as Partial<Feedback>) });
          return created;
        },
      }),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    // No config for this key, so it is free text: docs/ui.md section 7.7.
    fireEvent.change(within(aside).getByLabelText("Value"), { target: { value: "calm" } });
    fireEvent.change(within(aside).getByLabelText("Comment"), { target: { value: "ok tone" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );

    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({
      run_id: STEP,
      trace_id: TRACE_ID,
      key: "tone",
      value: "calm",
      comment: "ok tone",
      source_type: "app",
    });
    expect(body).not.toHaveProperty("score");
    expect(typeof body.id).toBe("string");
    await waitFor(() => expect(api.requestsTo("GET /feedback").length).toBeGreaterThan(1));
  });

  it("gives an entry a valid id on an origin where randomUUID is missing", async () => {
    const getRandomValues = crypto.getRandomValues.bind(crypto);
    vi.stubGlobal("crypto", { getRandomValues });
    const { api } = renderApp(TRACE, routes({ "POST /feedback": () => entry() }));
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as { id: string };
    expect(body.id).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
    );
  });

  it("needs a key", async () => {
    const { api } = renderApp(TRACE, routes({ "POST /feedback": () => entry() }));
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    expect(await within(aside).findByText("Feedback needs a key.")).toBeTruthy();
    expect(api.requestsTo("POST /feedback")).toHaveLength(0);
  });

  it("keeps the form and the same id when a write is refused, for Try again", async () => {
    let calls = 0;
    const { api } = renderApp(
      TRACE,
      routes({
        "POST /feedback": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(503, "busy", "try later", { headers: { "retry-after": "1" } })
            : entry();
        },
      }),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    await within(aside).findByText("try later");
    expect(within(aside).getByLabelText<HTMLInputElement>(/^Key/).value).toBe("tone");

    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));

    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(2));
    const [first, second] = api
      .requestsTo("POST /feedback")
      .map((request) => (request.body as { id: string }).id);
    expect(second).toBe(first);
    await waitFor(() => expect(within(aside).queryByText("try later")).toBeNull());
  });

  it("offers the categories of a key's config as the score", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "GET /feedback-configs": () => ({
          items: [
            {
              feedback_key: "tone",
              is_lower_score_better: false,
              config: {
                type: "categorical",
                categories: [
                  { value: 0, label: "rude" },
                  { value: 1, label: "polite" },
                ],
              },
              created_at: "2026-11-07T11:59:00.000000Z",
              modified_at: "2026-11-07T11:59:00.000000Z",
            },
          ],
        }),
        "POST /feedback": () => entry(),
      }),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    await waitFor(() => expect(within(aside).getByRole("option", { name: "polite" })).toBeTruthy());
    fireEvent.change(within(aside).getByLabelText(/^Score/), { target: { value: "1" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({ score: 1 });
  });

  const config = (body: components["schemas"]["FeedbackConfigBody"]) => ({
    items: [
      {
        feedback_key: "tone",
        config: body,
        is_lower_score_better: false,
        created_at: "2026-11-07T11:59:00.000000Z",
        modified_at: "2026-11-07T11:59:00.000000Z",
      },
    ],
  });

  const openFormOnTone = async (body: components["schemas"]["FeedbackConfigBody"]) => {
    renderApp(TRACE, routes({ "GET /feedback-configs": () => config(body) }));
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    return aside;
  };

  it("says a one-sided range without reading a missing bound as a value", async () => {
    const aside = await openFormOnTone({ type: "continuous", min: 0, max: null });
    expect(await within(aside).findByLabelText("Score (at least 0)")).toBeTruthy();
  });

  it("says a range with only a top", async () => {
    const aside = await openFormOnTone({ type: "continuous", min: null, max: 5 });
    expect(await within(aside).findByLabelText("Score (at most 5)")).toBeTruthy();
  });

  it("says a range with both ends", async () => {
    const aside = await openFormOnTone({ type: "continuous", min: 0, max: 1 });
    expect(await within(aside).findByLabelText("Score (0 to 1)")).toBeTruthy();
  });

  it("shows a boolean score in Edit, and sends a change as a boolean", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "GET /feedback": () => ({ items: [entry({ score: true })], next_cursor: null }),
        "PATCH /feedback/{feedback_id}": (request) => entry(request.body as Partial<Feedback>),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    const field = within(aside).getByLabelText<HTMLSelectElement>("Score");
    expect(field.value).toBe("true");

    fireEvent.change(field, { target: { value: "false" } });
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")[0]?.body).toEqual({ score: false });
  });

  it("clears a score with null when it is blanked", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "PATCH /feedback/{feedback_id}": (request) => entry(request.body as Partial<Feedback>),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    fireEvent.change(within(aside).getByLabelText(/^Score/), { target: { value: "" } });
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")[0]?.body).toEqual({ score: null });
  });

  it("edits a score and a comment with a merge-patch of what changed", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "PATCH /feedback/{feedback_id}": (request) => entry(request.body as Partial<Feedback>),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    fireEvent.change(within(aside).getByLabelText(/^Score/), { target: { value: "1" } });
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(1));
    const request = api.requestsTo("PATCH /feedback/{feedback_id}")[0];
    expect(request?.headers.get("content-type")).toBe("application/merge-patch+json");
    expect(request?.body).toEqual({ score: 1 });
  });

  it("saves nothing when nothing changed, and clears a comment with null", async () => {
    const { api } = renderApp(
      TRACE,
      routes({
        "PATCH /feedback/{feedback_id}": () => entry(),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));
    await within(aside).findByRole("button", { name: "Edit" });
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(0);

    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    fireEvent.change(within(aside).getByLabelText("Comment"), { target: { value: "" } });
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /feedback/{feedback_id}")[0]?.body).toEqual({ comment: null });
  });

  it("deletes after a confirmation", async () => {
    const { api } = renderApp(TRACE, routes({ "DELETE /feedback/{feedback_id}": () => undefined }));
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    expect(api.requestsTo("DELETE /feedback/{feedback_id}")).toHaveLength(0);
    expect(within(aside).getByText(/cannot be undone/)).toBeTruthy();

    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(api.requestsTo("DELETE /feedback/{feedback_id}")).toHaveLength(1));
    await waitFor(() => expect(api.requestsTo("GET /feedback").length).toBeGreaterThan(1));
  });

  it("puts the delete question on the focus path, on the safe answer", async () => {
    const { api } = renderApp(TRACE, routes({ "DELETE /feedback/{feedback_id}": () => undefined }));
    const aside = await panel();
    await within(aside).findByText("helpfulness");

    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));

    const keep = within(aside).getByRole("button", { name: "Keep it" });
    expect(document.activeElement).toBe(keep);
    const question = within(aside).getByText("Delete this feedback? It cannot be undone.");
    expect(keep.getAttribute("aria-describedby")).toBe(question.id);
    expect(
      within(aside).getByRole("button", { name: "Delete" }).getAttribute("aria-describedby"),
    ).toBe(question.id);

    // The same Enter pressed again lands on Keep it, and nothing is deleted.
    fireEvent.click(document.activeElement as HTMLElement);
    await waitFor(() =>
      expect(document.activeElement).toBe(within(aside).getByRole("button", { name: "Delete" })),
    );
    expect(api.requestsTo("DELETE /feedback/{feedback_id}")).toHaveLength(0);
  });

  it("keeps the entry and says so when a delete fails", async () => {
    renderApp(
      TRACE,
      routes({
        "DELETE /feedback/{feedback_id}": () => new ApiFailure(403, "forbidden", "not yours"),
      }),
    );
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    expect(await within(aside).findByText("Not allowed")).toBeTruthy();
    expect(within(aside).getByText("helpfulness")).toBeTruthy();
  });

  it("takes the keyboard into a form that opens in place of its button", async () => {
    renderApp(TRACE, routes());
    const aside = await panel();
    await within(aside).findByText("helpfulness");

    fireEvent.click(within(aside).getByRole("button", { name: "Add feedback" }));
    expect(document.activeElement).toBe(within(aside).getByLabelText(/^Key/));
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));

    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    expect(document.activeElement).toBe(within(aside).getByLabelText(/^Score/));
  });

  it("hands the keyboard to Add feedback when the form goes away", async () => {
    renderApp(TRACE, routes({ "POST /feedback": () => entry() }));
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(aside).getByRole("button", { name: "Add feedback" }),
      ),
    );

    fireEvent.click(within(aside).getByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(aside).getByRole("button", { name: "Add feedback" }),
      ),
    );
  });

  it("hands the keyboard to Edit when an edit ends, and to Delete when a delete is kept", async () => {
    renderApp(TRACE, routes());
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Edit" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(within(aside).getByRole("button", { name: "Edit" })),
    );

    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Keep it" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(within(aside).getByRole("button", { name: "Delete" })),
    );
  });

  it("hands the keyboard on when a deleted entry leaves the page", async () => {
    renderApp(TRACE, routes({ "DELETE /feedback/{feedback_id}": () => undefined }));
    const aside = await panel();
    await within(aside).findByText("helpfulness");
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(
        within(aside).getByRole("button", { name: "Add feedback" }),
      ),
    );
  });

  it("hands the keyboard to the submit button when Try again is pressed", async () => {
    let calls = 0;
    renderApp(
      TRACE,
      routes({
        "POST /feedback": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(503, "busy", "try later", { headers: { "retry-after": "1" } })
            : new Promise<Feedback>(() => {});
        },
      }),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "tone" } });
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );
    await within(aside).findByText("try later");

    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));

    expect((document.activeElement as HTMLElement).textContent).toBe("Add feedback");
  });
});
