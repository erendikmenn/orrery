import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { DATASET_ID, dataset } from "../../test/dataset-fixtures.ts";
import { ApiFailure, RawBody, type FakeRoutes, fakeApi } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  rootlessTrace,
  run,
  traceOf,
  tracePageOf,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { QUEUE_ID, queue, runItem } from "../../test/queue-fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";
import { BulkActions, parseLimit, selectionRefusal, useBulkSelection } from "./bulk-actions.tsx";
import { rowFromRun } from "./trace-row.ts";

type RunQuery = components["schemas"]["RunQuery"];
type RunSummary = components["schemas"]["RunSummary"];
type FromRuns = components["schemas"]["ExamplesFromRuns"];

const TRACES = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/traces`;
const FROM_RUNS = "POST /datasets/{dataset_id}/examples/from-runs";
const QUEUE_ITEMS = "POST /annotation-queues/{queue_id}/items";

const written = { version: 4, as_of: "2026-11-07T12:00:00.000000Z", example_ids: ["e1", "e2"] };

/** Both reads of the list from one source, as in traces-page.test.tsx. */
const routes = (rows: RunSummary[], extra: FakeRoutes = {}) => {
  const query: NonNullable<FakeRoutes["POST /runs/query"]> =
    extra["POST /runs/query"] ?? (() => ({ items: rows, next_cursor: null }));
  return {
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID),
    "POST /runs/query": query,
    "POST /traces/query": async (request) => {
      const reply = await query(request);
      return reply instanceof ApiFailure || reply instanceof RawBody ? reply : tracePageOf(reply);
    },
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /annotation-queues": () => ({ items: [queue()], next_cursor: null }),
    [FROM_RUNS]: () => written,
    [QUEUE_ITEMS]: () => ({ items: [runItem()] }),
    ...extra,
  } satisfies FakeRoutes;
};

const table = () => screen.findByRole("table");
const button = (name: string) => screen.getByRole("button", { name });
const press = (name: string) => fireEvent.click(button(name));
const box = (name: string) =>
  screen.getByRole("checkbox", { name: new RegExp(`^Select ${name}, started `) });
const tick = (name: string) => fireEvent.click(box(name));

const start = async (rows: RunSummary[], extra: FakeRoutes = {}, path = TRACES) => {
  const app = renderApp(path, routes(rows, extra));
  await table();
  press("Select");
  return app;
};

const openDialog = async (name: string) => {
  press(name);
  return screen.findByRole("dialog", { name });
};

const choose = async (label: string, id: string) => {
  const picker = await screen.findByRole("combobox", { name: label });
  fireEvent.change(picker, { target: { value: id } });
};

const submit = (dialog: HTMLElement, name: string) =>
  fireEvent.click(within(dialog).getByRole("button", { name }));

/** An id left empty would fail in the fake fetch, later and as a second alert. */
const onlyTheFieldComplains = async (dialog: HTMLElement) => {
  await act(() => new Promise((resolve) => setTimeout(resolve, 30)));
  expect(within(dialog).getAllByRole("alert")).toHaveLength(1);
};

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

describe("what the page can send", () => {
  it("refuses an empty selection and one over the contract's limit", () => {
    expect(selectionRefusal(0)).toBe("Select at least one run first.");
    expect(selectionRefusal(1)).toBeNull();
    expect(selectionRefusal(1000)).toBeNull();
    expect(selectionRefusal(1001)).toBe("That is 1,001 runs. Select at most 1,000.");
  });

  it("reads a limit only as a whole number from 1 to 1,000", () => {
    expect(parseLimit("1")).toBe(1);
    expect(parseLimit(" 1000 ")).toBe(1000);
    for (const text of ["", "0", "1001", "2.5", "1e2", "-1", "ten"]) {
      expect(parseLimit(text)).toBeNull();
    }
  });
});

describe("the Select toggle", () => {
  it("keeps the table calm until it is pressed", async () => {
    const row = run({ name: "one" });
    renderApp(TRACES, routes([row]));
    await table();

    expect(screen.queryByRole("checkbox")).toBeNull();
    expect(screen.queryByRole("columnheader", { name: "Select" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add to dataset" })).toBeNull();
    expect(button("Select").getAttribute("aria-pressed")).toBe("false");

    press("Select");

    expect(button("Select").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("columnheader", { name: "Select" })).toBeTruthy();
    expect(box("one")).toBeTruthy();
    expect(button("Add to dataset")).toBeTruthy();
    expect(button("Add to review queue")).toBeTruthy();
  });

  it("is not offered with no rows to select", async () => {
    renderApp(TRACES, routes([]));

    await screen.findByText("No traces yet");

    expect(screen.queryByRole("button", { name: "Select" })).toBeNull();
  });

  it("names an unnamed row's checkbox", async () => {
    await start([run({ name: null })]);

    expect(box("unnamed")).toBeTruthy();
  });

  it("tells apart two runs that share a name by when they started", async () => {
    await start([
      run({ name: "same", start_time: "2026-11-07T11:58:00.000000Z" }),
      run({ name: "same", start_time: "2026-11-07T11:59:30.000000Z" }),
    ]);

    const names = screen
      .getAllByRole("checkbox")
      .map((checkbox) => checkbox.getAttribute("aria-label"));
    expect(names).toHaveLength(2);
    expect(new Set(names).size).toBe(2);
    for (const name of names) {
      expect(name).toMatch(/^Select same, started /);
    }
  });

  it("counts what is ticked, and turning it off forgets the ticks", async () => {
    await start([run({ name: "one" }), run({ name: "two" })]);

    tick("one");
    tick("two");
    expect(screen.getByText("selected").textContent).toBe("2 selected");

    tick("two");
    expect(screen.getByText("selected").textContent).toBe("1 selected");

    press("Select");
    expect(screen.queryByText("selected")).toBeNull();
    press("Select");
    expect(screen.getByText("selected").textContent).toBe("0 selected");
    expect((box("one") as HTMLInputElement).checked).toBe(false);
  });

  it("does not follow the row's link when a checkbox is pressed", async () => {
    const { router } = await start([run({ name: "one" })]);

    tick("one");

    expect(router.state.location.pathname).toBe(TRACES);
  });

  it("is only pressable as Add to dataset with something to add", async () => {
    await start([run({ name: "one" })]);

    expect(button("Add to dataset").getAttribute("aria-disabled")).toBe("true");
    tick("one");
    expect(button("Add to dataset").getAttribute("aria-disabled")).not.toBe("true");
  });

  it("hides the actions while the table has no rows, even with Select on", async () => {
    const row = run({ name: "one" });
    const { router } = await start([row], {
      "POST /runs/query": (request) => ({
        items: (request.body as RunQuery).search === "none" ? [] : [row],
        next_cursor: null,
      }),
    });
    expect(button("Add to dataset")).toBeTruthy();

    router.history.push(`${TRACES}?q=none`);

    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Add to dataset" })).toBeNull(),
    );
  });

  it("drops a ticked row that a change of filter takes out of the list", async () => {
    const kept = run({ name: "kept" });
    const gone = run({ name: "gone" });
    const { router } = await start([kept, gone], {
      "POST /runs/query": (request) => ({
        items: (request.body as RunQuery).search === "kept" ? [kept] : [kept, gone],
        next_cursor: null,
      }),
    });
    tick("kept");
    tick("gone");
    expect(screen.getByText("selected").textContent).toBe("2 selected");

    router.history.push(`${TRACES}?q=kept`);

    await waitFor(() =>
      expect(screen.queryByRole("checkbox", { name: /^Select gone, started / })).toBeNull(),
    );
    expect(screen.getByText("selected").textContent).toBe("1 selected");
  });
});

describe("a trace without a root", () => {
  const listed = (items: components["schemas"]["TraceSummary"][]) => ({
    "POST /traces/query": () => ({ items, next_cursor: null }),
  });

  it("cannot be ticked, and says why", async () => {
    await start([], listed([rootlessTrace(run({ name: "head" }))]));

    const headBox = screen.getByRole<HTMLInputElement>("checkbox", {
      name: /^Select head: not available, root not received yet$/,
    });

    expect(headBox.disabled).toBe(true);
    expect(headBox.checked).toBe(false);
    expect(screen.getByText("Traces without a root cannot be selected.")).toBeTruthy();
  });

  it("cannot be ticked when its root never came", async () => {
    await start([], listed([rootlessTrace(run({ name: "head" }), { root_state: "absent" })]));

    const headBox = screen.getByRole<HTMLInputElement>("checkbox", {
      name: /^Select head: not available, no root received$/,
    });

    expect(headBox.disabled).toBe(true);
    expect(headBox.checked).toBe(false);
  });

  it("leaves the list when only the rooted row beside it was ticked", async () => {
    const rooted = run({ name: "rooted" });
    const head = run({ name: "head" });
    const { api } = await start([], listed([rootlessTrace(head), traceOf(rooted)]));

    tick("rooted");
    await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(await screen.findByRole("dialog", { name: "Add to dataset" }), "Add to dataset");
    await screen.findByRole("link", { name: "golden answers" });

    const body = api.requestsTo(FROM_RUNS)[0]?.body as FromRuns;
    expect(body.runs).toEqual([{ run_id: rooted.id, trace_id: rooted.trace_id }]);
  });

  it("sends the trace's own head run for a rooted row", async () => {
    const head = run({ name: "my root", trace_id: "00000000-0000-4000-8000-00000000cccc" });
    const { api } = await start([], listed([traceOf(head)]));

    tick("my root");
    await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(
      await screen.findByRole("dialog", { name: "Add to review queue" }),
      "Add to review queue",
    );
    await screen.findByRole("link", { name: "support answers" });

    expect(api.requestsTo(QUEUE_ITEMS)[0]?.body).toEqual({ run_ids: [head.id] });
  });

  it("does not offer rootless rows through Add to dataset's count", async () => {
    await start([], listed([rootlessTrace(run({ name: "head" }))]));

    fireEvent.click(screen.getByRole("checkbox", { name: /^Select head: not available/ }));

    expect(screen.getByText("selected").textContent).toBe("0 selected");
    expect(button("Add to dataset").getAttribute("aria-disabled")).toBe("true");
  });
});

describe("ticks when the table reads another source", () => {
  // An OTLP root's run id is not its trace id, so a row's key changes with the source.
  const otlpRoot = () =>
    run({ name: "otel root", trace_id: "00000000-0000-4000-8000-00000000dddd" });

  it("keeps a row ticked across a sort, which reads runs instead of traces", async () => {
    const { api } = await start([otlpRoot()]);
    tick("otel root");
    expect(screen.getByText("selected").textContent).toBe("1 selected");

    fireEvent.click(button("Latency"));
    await waitFor(() => expect(api.requestsTo("POST /runs/query").length).toBeGreaterThan(0));

    await waitFor(() =>
      expect(
        screen.getByRole<HTMLInputElement>("checkbox", { name: /^Select otel root, started / })
          .checked,
      ).toBe(true),
    );
    expect(screen.getByText("selected").textContent).toBe("1 selected");
  });

  it("does not count a ticked run once its row is a trace without a root", async () => {
    const child = run({ name: "a child", trace_id: "00000000-0000-4000-8000-00000000eeee" });
    await start([child], {
      "POST /traces/query": () => ({ items: [rootlessTrace(child)], next_cursor: null }),
    });

    fireEvent.click(button("Every run"));
    await waitFor(() => tick("a child"));
    expect(screen.getByText("selected").textContent).toBe("1 selected");

    fireEvent.click(button("Every run"));
    await screen.findByRole("checkbox", { name: /^Select a child: not available/ });

    expect(screen.getByText("selected").textContent).toBe("0 selected");
    expect(button("Add to dataset").getAttribute("aria-disabled")).toBe("true");
  });
});

describe("a form and the list behind it", () => {
  const listThatLosesTheRow = () => {
    const other = run({ name: "other" });
    let items: RunSummary[] = [run({ name: "one" }), other];
    return {
      first: items[0] as RunSummary,
      empty: () => {
        items = [other];
      },
      extra: { "POST /runs/query": () => ({ items, next_cursor: null }) },
    };
  };

  /** Reads the list again the way a poll would, and waits for its row to go. */
  const rereadWithoutTheRow = async (app: { queryClient: QueryClient }, empty: () => void) => {
    empty();
    await act(() => app.queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "runs"] }));
    await waitFor(() => expect(screen.getByText("selected").textContent).toBe("0 selected"));
  };

  it("the dataset form sends the runs it opened with", async () => {
    const { first, empty, extra } = listThatLosesTheRow();
    const app = await start([], extra);
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);

    await rereadWithoutTheRow(app, empty);

    expect(within(dialog).getByText(/The run becomes one example/)).toBeTruthy();
    submit(dialog, "Add to dataset");
    await screen.findByText(/as version/);
    expect(app.api.requestsTo(FROM_RUNS)[0]?.body).toEqual({
      runs: [{ run_id: first.id, trace_id: first.trace_id }],
      use_outputs_as_reference: true,
    });
  });

  it("the queue form keeps its choice and sends the runs it opened with", async () => {
    const { first, empty, extra } = listThatLosesTheRow();
    const app = await start([], extra);
    tick("one");
    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);

    await rereadWithoutTheRow(app, empty);

    expect(
      (within(dialog).getByRole("radio", { name: "The 1 run selected" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
    submit(dialog, "Add to review queue");
    await screen.findByRole("link", { name: "support answers" });
    expect(app.api.requestsTo(QUEUE_ITEMS)[0]?.body).toEqual({ run_ids: [first.id] });
  });
});

describe("moving to another project", () => {
  const OTHER = `/w/${WORKSPACE_ID}/p/${OTHER_PROJECT_ID}/traces`;

  it("turns Select off and forgets the result of the last action", async () => {
    const { router } = await start([run({ name: "one" })]);
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");
    await screen.findByText(/as version/);

    await act(() => router.navigate({ href: OTHER }));

    await waitFor(() => expect(router.state.location.pathname).toBe(OTHER));
    expect(screen.queryByText(/as version/)).toBeNull();
    expect(button("Select").getAttribute("aria-pressed")).toBe("false");
    expect(screen.queryByRole("checkbox")).toBeNull();
  });

  it("closes a form that was open on the project left behind", async () => {
    const { router } = await start([run({ name: "one" })]);
    tick("one");
    await openDialog("Add to dataset");

    await act(() => router.navigate({ href: OTHER }));

    await waitFor(() => expect(router.state.location.pathname).toBe(OTHER));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("Add to dataset", () => {
  it("says to select first, and opens nothing, while nothing is selected", async () => {
    await start([run()]);

    press("Add to dataset");

    expect(await screen.findByText("Select at least one run first.")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("sends each run with its trace, then names the new version and links to the dataset", async () => {
    const first = run({ name: "one", id: "11111111-0000-4000-8000-000000000001", trace_id: "t1" });
    const second = run({ name: "two", id: "11111111-0000-4000-8000-000000000002", trace_id: "t2" });
    const { api, queryClient } = await start([first, second]);
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    tick("one");
    tick("two");

    const dialog = await openDialog("Add to dataset");
    expect(within(dialog).getByText(/Each of the 2 runs becomes one example/)).toBeTruthy();
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");

    expect(await screen.findByText(/as version/)).toBeTruthy();
    const body = api.requestsTo(FROM_RUNS)[0]?.body as FromRuns;
    expect(api.requestsTo(FROM_RUNS)[0]?.path).toBe(`/datasets/${DATASET_ID}/examples/from-runs`);
    expect(body).toEqual({
      runs: [
        { run_id: first.id, trace_id: "t1" },
        { run_id: second.id, trace_id: "t2" },
      ],
      use_outputs_as_reference: true,
    });
    const link = screen.getByRole("link", { name: "golden answers" });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`);
    expect(link.parentElement?.textContent).toBe("Added 2 runs to golden answers as version 4.");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("selected").textContent).toBe("0 selected");
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: [WORKSPACE_ID, "datasets"] }),
    );
  });

  it("speaks of one run as one run", async () => {
    await start([run({ name: "one" })]);
    tick("one");

    const dialog = await openDialog("Add to dataset");

    expect(
      within(dialog).getByText(/^The run becomes one example, in one new version\.$/),
    ).toBeTruthy();
    expect(within(dialog).queryByText(/Each of the/)).toBeNull();
  });

  it("asks for a dataset, and sends nothing, when none is chosen", async () => {
    const { api } = await start([run({ name: "one" })]);
    tick("one");

    const dialog = await openDialog("Add to dataset");
    await screen.findByRole("combobox", { name: "Dataset" });
    submit(dialog, "Add to dataset");

    expect(await within(dialog).findByText("Choose a dataset.")).toBeTruthy();
    await onlyTheFieldComplains(dialog);
    expect(api.requestsTo(FROM_RUNS)).toHaveLength(0);
  });

  it("clears the note when a box is ticked, because it spoke of the last action", async () => {
    await start([run({ name: "one" })]);
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");
    await screen.findByText(/as version/);

    tick("one");

    expect(screen.queryByText(/as version/)).toBeNull();
  });

  it("clears the note when the review queue form opens", async () => {
    await start([run({ name: "one" })]);
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");
    await screen.findByText(/as version/);

    await openDialog("Add to review queue");

    expect(screen.queryByText(/as version/)).toBeNull();
  });

  it("takes the 'choose a dataset' message away once one is chosen", async () => {
    await start([run({ name: "one" })]);
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await screen.findByRole("combobox", { name: "Dataset" });
    submit(dialog, "Add to dataset");
    expect(await within(dialog).findByText("Choose a dataset.")).toBeTruthy();

    await choose("Dataset", DATASET_ID);

    expect(within(dialog).queryByText("Choose a dataset.")).toBeNull();
  });

  it("moves focus to the submit button when Try again goes away", async () => {
    let attempts = 0;
    await start([run({ name: "one" })], {
      [FROM_RUNS]: () => {
        attempts += 1;
        return attempts === 1
          ? new ApiFailure(500, "internal_error", "it broke")
          : new Promise(() => {});
      },
    });
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");
    const again = await within(dialog).findByRole("button", { name: "Try again" });
    again.focus();

    fireEvent.click(again);

    await within(dialog).findByRole("button", { name: "Adding ..." });
    expect(document.activeElement).toBe(within(dialog).getByRole("button", { name: "Adding ..." }));
  });

  it("warns only about the runs still running", async () => {
    await start([
      run({ name: "open", status: "pending", end_time: null, latency_ms: null }),
      run({ name: "done" }),
    ]);
    tick("open");
    tick("done");

    const dialog = await openDialog("Add to dataset");

    expect(
      within(dialog).getByText(/^1 run still running: an example keeps only what has arrived/),
    ).toBeTruthy();
  });

  it("gives no warning when every selected run has finished", async () => {
    await start([run({ name: "one" }), run({ name: "two" })]);
    tick("one");
    tick("two");

    const dialog = await openDialog("Add to dataset");

    expect(within(dialog).queryByText(/still running/)).toBeNull();
  });

  it("says when some of the runs are still running", async () => {
    await start([run({ name: "open", status: "pending", end_time: null, latency_ms: null })]);
    tick("open");

    const dialog = await openDialog("Add to dataset");

    expect(
      within(dialog).getByText(/1 run still running: an example keeps only what has arrived/),
    ).toBeTruthy();
  });

  it("keeps the form and offers Try again when the write fails", async () => {
    let attempts = 0;
    const { api } = await start([run({ name: "one" })], {
      [FROM_RUNS]: () => {
        attempts += 1;
        return attempts === 1 ? new ApiFailure(500, "internal_error", "it broke") : written;
      },
    });
    tick("one");

    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");

    expect(await within(dialog).findByText("it broke")).toBeTruthy();
    expect(screen.getByRole("dialog", { name: "Add to dataset" })).toBeTruthy();
    expect(api.requestsTo(FROM_RUNS)).toHaveLength(1);

    fireEvent.click(within(dialog).getByRole("button", { name: "Try again" }));

    await screen.findByText(/as version/);
    expect(api.requestsTo(FROM_RUNS)).toHaveLength(2);
  });

  it("shows a refusal with no Try again, and the ticks stay", async () => {
    await start([run({ name: "one" })], {
      [FROM_RUNS]: () => new ApiFailure(404, "not_found", "dataset not found"),
    });
    tick("one");

    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");

    expect(await within(dialog).findByText("dataset not found")).toBeTruthy();
    expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByText("selected").textContent).toBe("1 selected");
  });

  it("cannot be dismissed while the write is under way", async () => {
    let finish: (reply: typeof written) => void = () => {};
    await start([run({ name: "one" })], {
      [FROM_RUNS]: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    tick("one");

    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");

    const busy = await within(dialog).findByRole("button", { name: "Adding ..." });
    expect(busy.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("dialog", { name: "Add to dataset" })).toBeTruthy();
    const escape = new Event("cancel", { cancelable: true });
    dialog.dispatchEvent(escape);
    expect(escape.defaultPrevented).toBe(true);

    finish(written);
    await screen.findByText(/as version/);
  });

  it("opens on the Dataset select, not on a wrapper the browser could focus instead", async () => {
    let release: (reply: unknown) => void = () => {};
    await start([run({ name: "one" })], {
      "GET /datasets": () =>
        new Promise((resolve) => {
          release = () => resolve({ items: [dataset()], next_cursor: null });
        }),
    });
    tick("one");
    const dialog = await openDialog("Add to dataset");

    release(null);

    const select = await within(dialog).findByRole("combobox", { name: "Dataset" });
    expect(dialog.querySelector("[tabindex]")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(select));
  });

  it("does not pull the focus back from someone who moved it while the list loaded", async () => {
    let release: (reply: unknown) => void = () => {};
    await start([run({ name: "one" })], {
      "GET /datasets": () =>
        new Promise((resolve) => {
          release = () => resolve({ items: [dataset()], next_cursor: null });
        }),
    });
    tick("one");
    const dialog = await openDialog("Add to dataset");
    const cancel = within(dialog).getByRole("button", { name: "Cancel" });
    await act(() => new Promise((resolve) => setTimeout(resolve, 10)));

    cancel.focus();
    release(null);

    await within(dialog).findByRole("combobox", { name: "Dataset" });
    expect(document.activeElement).toBe(cancel);
  });

  it("sends one write when the busy submit button is pressed again", async () => {
    let finish: (reply: typeof written) => void = () => {};
    const { api } = await start([run({ name: "one" })], {
      [FROM_RUNS]: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    tick("one");
    const dialog = await openDialog("Add to dataset");
    await choose("Dataset", DATASET_ID);
    submit(dialog, "Add to dataset");

    const busy = await within(dialog).findByRole("button", { name: "Adding ..." });
    fireEvent.click(busy);
    fireEvent.submit(busy.closest("form") as HTMLFormElement);
    await act(() => new Promise((resolve) => setTimeout(resolve, 30)));

    expect(api.requestsTo(FROM_RUNS)).toHaveLength(1);
    finish(written);
    await screen.findByText(/as version/);
  });

  it("says when the workspace has no dataset, and links to the datasets", async () => {
    await start([run({ name: "one" })], {
      "GET /datasets": () => ({ items: [], next_cursor: null }),
    });
    tick("one");

    const dialog = await openDialog("Add to dataset");

    expect(await within(dialog).findByText(/This workspace has no datasets yet/)).toBeTruthy();
    expect(within(dialog).getByRole("link", { name: "Datasets" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/datasets`,
    );
  });

  it("shows loading, then a failed read of the datasets with Try again", async () => {
    let attempts = 0;
    await start([run({ name: "one" })], {
      "GET /datasets": () => {
        attempts += 1;
        return attempts === 1
          ? new ApiFailure(500, "internal_error", "cannot read")
          : { items: [dataset()], next_cursor: null };
      },
    });
    tick("one");

    const dialog = await openDialog("Add to dataset");
    expect(within(dialog).getByText("Loading datasets ...")).toBeTruthy();
    expect(await within(dialog).findByText("cannot read")).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: "Try again" }));

    expect(await within(dialog).findByRole("combobox", { name: "Dataset" })).toBeTruthy();
  });
});

describe("Add to review queue", () => {
  it("sends the selection by its run ids", async () => {
    const first = run({ name: "one" });
    const { api, queryClient } = await start([first, run({ name: "two" })]);
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    tick("one");

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    expect(await screen.findByRole("link", { name: "support answers" })).toBeTruthy();
    for (const queryKey of [
      [WORKSPACE_ID, "queue", QUEUE_ID, "items"],
      [WORKSPACE_ID, "queue", QUEUE_ID],
      [WORKSPACE_ID, "queues"],
    ]) {
      expect(invalidate).toHaveBeenCalledWith(expect.objectContaining({ queryKey }));
    }
    expect(api.requestsTo(QUEUE_ITEMS)[0]?.path).toBe(`/annotation-queues/${QUEUE_ID}/items`);
    expect(api.requestsTo(QUEUE_ITEMS)[0]?.body).toEqual({ run_ids: [first.id] });
    expect(screen.getByRole("link", { name: "support answers" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/queues/${QUEUE_ID}`,
    );
    expect(screen.getByRole("link", { name: "support answers" }).parentElement?.textContent).toBe(
      "1 run is in support answers.",
    );
    expect(screen.getByText("selected").textContent).toBe("0 selected");
  });

  it("offers all matching when nothing is selected, without a choice to make", async () => {
    await start([run()]);

    const dialog = await openDialog("Add to review queue");

    expect(within(dialog).queryByRole("radio")).toBeNull();
    expect(within(dialog).getByRole("textbox", { name: /At most/ })).toBeTruthy();
    expect(within(dialog).getByText(/^The root runs that themselves match/)).toBeTruthy();
  });

  it("starts on the selection, and all matching sends the list's own query", async () => {
    const { api } = await start([run({ name: "one" })], {}, `${TRACES}?q=refund&errors=true`);
    tick("one");

    const dialog = await openDialog("Add to review queue");
    expect(
      (within(dialog).getByRole("radio", { name: "The 1 run selected" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
    expect(within(dialog).queryByRole("textbox", { name: /At most/ })).toBeNull();

    fireEvent.click(within(dialog).getByRole("radio", { name: "All matching" }));
    fireEvent.change(within(dialog).getByRole("textbox", { name: /At most/ }), {
      target: { value: "25" },
    });
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    await screen.findByRole("link", { name: "support answers" });
    const listed = api.requestsTo("POST /traces/query").at(-1)?.body as RunQuery;
    expect(api.requestsTo(QUEUE_ITEMS)[0]?.body).toEqual({
      run_filter: {
        project_ids: [PROJECT_ID],
        time_range: listed.time_range,
        filter: listed.filter,
        search: "refund",
        root_only: true,
        sort: { field: "start_time", direction: "desc" },
        include_feedback_stats: false,
        limit: 50,
      },
      max_items: 25,
    });
  });

  it("says what all matching reaches on the traces view: roots that match, never a rootless trace", async () => {
    await start([run({ name: "one" })]);

    const dialog = await openDialog("Add to review queue");

    expect(
      within(dialog).getByText(
        /The root runs that themselves match .* neither is a trace without a root/,
      ),
    ).toBeTruthy();
  });

  it("says what all matching reaches in a sort of another column", async () => {
    await start([run()], {}, `${TRACES}?sort=latency_ms`);

    const dialog = await openDialog("Add to review queue");

    expect(
      within(dialog).getByText(/Every root run .* Traces without a root are not added/),
    ).toBeTruthy();
  });

  it("names plain runs on the runs view", async () => {
    await start([run()], {}, `${TRACES}?view=runs`);

    const dialog = await openDialog("Add to review queue");

    expect(within(dialog).getByText(/^Every run this list's search/)).toBeTruthy();
  });

  it("sends the query of the root runs, whatever rootless rows the list holds", async () => {
    const { api } = await start([], {
      "POST /traces/query": () => ({
        items: [rootlessTrace(run({ name: "head" })), traceOf(run({ name: "rooted" }))],
        next_cursor: null,
      }),
    });

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    await screen.findByRole("link", { name: "support answers" });
    const sent = api.requestsTo(QUEUE_ITEMS)[0]?.body as { run_filter: RunQuery };
    expect(sent.run_filter.root_only).toBe(true);
  });

  it("reads every run in the runs view", async () => {
    const { api } = await start([run()], {}, `${TRACES}?view=runs`);

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    await screen.findByRole("link", { name: "support answers" });
    const sent = api.requestsTo(QUEUE_ITEMS)[0]?.body as { run_filter: RunQuery };
    expect(sent.run_filter.root_only).toBe(false);
  });

  it("takes the limit's message away once the field changes", async () => {
    await start([run()]);
    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    const field = within(dialog).getByRole("textbox", { name: /At most/ });
    fireEvent.change(field, { target: { value: "1001" } });
    submit(dialog, "Add to review queue");
    expect(await within(dialog).findByText("Enter a whole number from 1 to 1,000.")).toBeTruthy();

    fireEvent.change(field, { target: { value: "10" } });

    expect(within(dialog).queryByText("Enter a whole number from 1 to 1,000.")).toBeNull();
  });

  it("takes the 'choose a review queue' message away once one is chosen", async () => {
    await start([run()]);
    const dialog = await openDialog("Add to review queue");
    await screen.findByRole("combobox", { name: "Review queue" });
    submit(dialog, "Add to review queue");
    expect(await within(dialog).findByText("Choose a review queue.")).toBeTruthy();

    await choose("Review queue", QUEUE_ID);

    expect(within(dialog).queryByText("Choose a review queue.")).toBeNull();
  });

  it("explains why a selection over 1,000 cannot be sent and keeps its radio off", async () => {
    const rows = Array.from({ length: 1001 }, () => rowFromRun(run()));
    vi.stubGlobal("fetch", fakeApi(routes([])).fetch);
    const queryClient = new QueryClient();
    function Harness() {
      const bulk = useBulkSelection("scope");
      return (
        <QueryClientProvider client={queryClient}>
          <button type="button" onClick={() => rows.forEach((row) => bulk.toggleRow(row.id))}>
            all
          </button>
          <BulkActions
            workspaceId={WORKSPACE_ID}
            bulk={bulk}
            rows={rows}
            shown
            matching={() => {
              throw new Error("not asked for");
            }}
            source="every run"
          />
        </QueryClientProvider>
      );
    }
    render(<Harness />);

    press("all");
    expect(screen.getByText("selected").textContent).toBe("1,001 selected");
    const dialog = await openDialog("Add to review queue");

    const radio = within(dialog).getByRole("radio", {
      name: "The 1,001 runs selected",
    }) as HTMLInputElement;
    expect(radio.disabled).toBe(true);
    expect(radio.checked).toBe(false);
    expect(
      (within(dialog).getByRole("radio", { name: "All matching" }) as HTMLInputElement).checked,
    ).toBe(true);
    expect(within(dialog).getByText("That is 1,001 runs. Select at most 1,000.")).toBeTruthy();
  });

  it("does not use the previous list's window for a query still being read", async () => {
    const { api, router } = await start([run({ name: "one" })], {
      "POST /runs/query": (request) => {
        const { from, to } = (request.body as RunQuery).time_range;
        const width = new Date(to).getTime() - new Date(from).getTime();
        return width < 2 * 3_600_000
          ? new Promise(() => {})
          : { items: [run({ name: "one" })], next_cursor: null };
      },
    });

    await act(async () => {
      await router.navigate({ href: `${TRACES}?range=1h` });
    });
    await waitFor(() =>
      expect(api.requestsTo("POST /traces/query").length).toBeGreaterThanOrEqual(2),
    );

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");
    await screen.findByRole("link", { name: "support answers" });

    const body = api.requestsTo(QUEUE_ITEMS)[0]?.body as { run_filter: RunQuery };
    const sent = body.run_filter;
    const width = new Date(sent.time_range.to).getTime() - new Date(sent.time_range.from).getTime();
    expect(width).toBe(3_600_000);
  });

  it("says when the limit was reached, because more may match", async () => {
    await start([run()], {
      [QUEUE_ITEMS]: () => ({ items: [runItem(), runItem()] }),
    });

    const dialog = await openDialog("Add to review queue");
    fireEvent.change(within(dialog).getByRole("textbox", { name: /At most/ }), {
      target: { value: "2" },
    });
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    const link = await screen.findByRole("link", { name: "support answers" });
    expect(link.parentElement?.textContent).toBe(
      "2 runs are in support answers. That is the limit: more may match.",
    );
  });

  it("does not claim the limit with fewer runs than it", async () => {
    await start([run()], { [QUEUE_ITEMS]: () => ({ items: [runItem()] }) });

    const dialog = await openDialog("Add to review queue");
    fireEvent.change(within(dialog).getByRole("textbox", { name: /At most/ }), {
      target: { value: "2" },
    });
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    const link = await screen.findByRole("link", { name: "support answers" });
    expect(link.parentElement?.textContent).toBe("1 run is in support answers.");
  });

  it("says when nothing matched", async () => {
    await start([run()], { [QUEUE_ITEMS]: () => ({ items: [] }) });

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    expect(await screen.findByText("No run matched, so nothing was added.")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "support answers" })).toBeNull();
  });

  it("refuses a limit that is not a whole number from 1 to 1,000", async () => {
    const { api } = await start([run()]);

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    fireEvent.change(within(dialog).getByRole("textbox", { name: /At most/ }), {
      target: { value: "1001" },
    });
    submit(dialog, "Add to review queue");

    expect(await within(dialog).findByText("Enter a whole number from 1 to 1,000.")).toBeTruthy();
    expect(api.requestsTo(QUEUE_ITEMS)).toHaveLength(0);
  });

  it("asks for a queue, and sends nothing, when none is chosen", async () => {
    const { api } = await start([run()]);

    const dialog = await openDialog("Add to review queue");
    await screen.findByRole("combobox", { name: "Review queue" });
    submit(dialog, "Add to review queue");

    expect(await within(dialog).findByText("Choose a review queue.")).toBeTruthy();
    await onlyTheFieldComplains(dialog);
    expect(api.requestsTo(QUEUE_ITEMS)).toHaveLength(0);
  });

  it("says when the workspace has no review queue", async () => {
    await start([run()], { "GET /annotation-queues": () => ({ items: [], next_cursor: null }) });

    const dialog = await openDialog("Add to review queue");

    expect(await within(dialog).findByText(/This workspace has no review queues yet/)).toBeTruthy();
  });

  it("sends one write when the busy submit button is pressed again", async () => {
    let finish: (reply: { items: ReturnType<typeof runItem>[] }) => void = () => {};
    const { api } = await start([run({ name: "one" })], {
      [QUEUE_ITEMS]: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    tick("one");
    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    const busy = await within(dialog).findByRole("button", { name: "Adding ..." });
    fireEvent.click(busy);
    fireEvent.submit(busy.closest("form") as HTMLFormElement);
    await act(() => new Promise((resolve) => setTimeout(resolve, 30)));

    expect(api.requestsTo(QUEUE_ITEMS)).toHaveLength(1);
    finish({ items: [runItem()] });
    await screen.findByRole("link", { name: "support answers" });
  });

  it("keeps the form when the write fails, with the choice made", async () => {
    await start([run({ name: "one" })], {
      [QUEUE_ITEMS]: () => new ApiFailure(404, "not_found", "annotation queue not found"),
    });
    tick("one");

    const dialog = await openDialog("Add to review queue");
    await choose("Review queue", QUEUE_ID);
    submit(dialog, "Add to review queue");

    expect(await within(dialog).findByText("annotation queue not found")).toBeTruthy();
    expect(
      (within(dialog).getByRole("combobox", { name: "Review queue" }) as HTMLSelectElement).value,
    ).toBe(QUEUE_ID);
    expect(screen.getByText("selected").textContent).toBe("1 selected");
  });
});
