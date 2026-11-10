import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { DATASET_ID, EXAMPLE_ID, dataset, example } from "../../test/dataset-fixtures.ts";
import {
  EXPERIMENT_ID,
  aggregates,
  comparison,
  comparisonRow,
  comparisonRun,
  sdkExperiment,
} from "../../test/experiment-fixtures.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { OTHER_WORKSPACE_ID, WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type Schemas = components["schemas"];

const OTHER_ID = "00000000-0000-4000-8000-0000000000f9";
const FEEDBACK_ID = "00000000-0000-4000-8000-0000000000f4";
const PAGE = `/w/${WORKSPACE_ID}/experiments/compare`;
const BOTH = `${PAGE}?ids=${EXPERIMENT_ID},${OTHER_ID}`;

const base = (name: string, id: string, fields: Partial<Schemas["Experiment"]> = {}) =>
  sdkExperiment({ id, name, ...fields });
const baseline = () => base("baseline run", EXPERIMENT_ID);
const other = (fields: Partial<Schemas["Experiment"]> = {}) => base("second run", OTHER_ID, fields);

function score(
  value: number | boolean | null,
  fields: Partial<Schemas["ComparisonFeedback"]> = {},
) {
  return {
    feedback_id: FEEDBACK_ID,
    score: value,
    value: null,
    comment: null,
    truncated: false,
    source_run_id: null,
    ...fields,
  } satisfies Schemas["ComparisonFeedback"];
}

const run = (correct: number | boolean | null, fields: Partial<Schemas["ComparisonRun"]> = {}) =>
  comparisonRun({ feedback: { correct: [score(correct)] }, ...fields });

const row = (first: Schemas["ComparisonRun"][], second: Schemas["ComparisonRun"][]) =>
  comparisonRow(first, { results: { [EXPERIMENT_ID]: first, [OTHER_ID]: second } });

const compareReply = (rows: Schemas["ComparisonRow"][], fields = {}) =>
  comparison(rows, { experiments: [baseline(), other()], ...fields });

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /datasets/{dataset_id}": () => dataset(),
    "GET /experiments": () => ({
      items: [baseline(), other(), base("third run", "00000000-0000-4000-8000-0000000000fa")],
      next_cursor: null,
    }),
    "GET /experiments/{experiment_id}": () => baseline(),
    "GET /feedback-configs": () => ({ items: [] }),
    "POST /experiments/compare": () => compareReply([row([run(1)], [run(0.5)])]),
    ...extra,
  }) satisfies FakeRoutes;

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1200, 440);
});

afterEach(() => {
  removeSize();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("what is compared", () => {
  it("says one to ten must be picked when the URL names none, and asks for nothing", async () => {
    const { api } = renderApp(PAGE, routes());
    expect(await screen.findByText("Pick one to 10 experiments")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All experiments" })).toBeTruthy();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(0);
  });

  it("refuses more than ten and keeps the first ten on request", async () => {
    const ids = Array.from({ length: 12 }, (_, index) => `id-${index}`).join(",");
    const { api } = renderApp(`${PAGE}?ids=${ids}`, routes());
    expect(await screen.findByText("At most 10 experiments can be compared")).toBeTruthy();
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Keep the first 10" }));
    await waitFor(() => expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1));
    const body = api.requestsTo("POST /experiments/compare")[0]?.body as {
      experiment_ids: string[];
    };
    expect(body.experiment_ids).toHaveLength(10);
  });

  it("asks for the ids of the URL, in order, and no feedback filter by default", async () => {
    const { api } = renderApp(BOTH, routes());
    expect(await screen.findByRole("table", { name: "Comparison" })).toBeTruthy();
    const { body } = api.requestsTo("POST /experiments/compare")[0] as { body: unknown };
    expect(body).toMatchObject({ experiment_ids: [EXPERIMENT_ID, OTHER_ID], limit: 50 });
    expect((body as { feedback_keys?: string[] }).feedback_keys).toBeUndefined();
  });

  it("sends the keys of the URL, so a comma in a key survives", async () => {
    const { api } = renderApp(`${BOTH}&keys=correct,a%252Cb`, routes());
    expect(await screen.findByRole("table", { name: "Comparison" })).toBeTruthy();
    const { body } = api.requestsTo("POST /experiments/compare")[0] as { body: unknown };
    expect((body as { feedback_keys: string[] }).feedback_keys).toEqual(["correct", "a,b"]);
  });
});

describe("the band and a row", () => {
  it("shows each experiment's aggregates and names the first as the baseline", async () => {
    renderApp(BOTH, routes());
    const band = await screen.findByRole("region", { name: "baseline run" });
    expect(within(band).getByText("baseline")).toBeTruthy();
    expect(within(band).getByText("25.0%")).toBeTruthy();
    expect(within(band).getByText("0.75")).toBeTruthy();
    expect(
      within(screen.getByRole("region", { name: "second run" })).queryByText("baseline"),
    ).toBeNull();
  });

  it("puts input, reference, each output and its score on one row", async () => {
    renderApp(BOTH, routes());
    const table = await screen.findByRole("table", { name: "Comparison" });
    const cells = within(table).getAllByRole("row")[1] as HTMLElement;
    expect(within(cells).getByText('{"question":"what is six times seven"}')).toBeTruthy();
    expect(within(cells).getByText('{"answer":"42"}')).toBeTruthy();
    expect(within(cells).getAllByText('{"output":"forty-two"}')).toHaveLength(2);
    expect(within(cells).getByText("1")).toBeTruthy();
    expect(within(cells).getByText("0.5")).toBeTruthy();
  });

  it("links each result to its trace", async () => {
    renderApp(BOTH, routes());
    const table = await screen.findByRole("table", { name: "Comparison" });
    const links = within(table).getAllByRole("link");
    expect(links[0]?.getAttribute("href")).toContain("/traces/");
  });

  it("names a long score value in full on hover, since the column cuts it", async () => {
    const long = "partially correct but missing the second clause";
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1)],
              [comparisonRun({ feedback: { correct: [score(null, { value: long })] } })],
            ),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const value = within(table).getByText(long);
    expect(value.closest("[title]")?.getAttribute("title")).toBe(long);
  });

  it("reads a score below the baseline in accent, with the word", async () => {
    renderApp(BOTH, routes());
    const table = await screen.findByRole("table", { name: "Comparison" });
    const worse = within(table).getByText("0.5").parentElement as HTMLElement;
    expect(worse.className).toContain("text-accent");
    expect(worse.textContent).toContain("worse");
  });

  it("keeps the word worse whole, and cuts only the number beside it", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => compareReply([row([run(1)], [run(0.5)])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const word = await within(table).findByText("worse");
    expect(word.className).toContain("shrink-0");
    expect(within(table).getByText("0.5").className).toContain("truncate");
    expect(word.parentElement?.getAttribute("title")).toBe("0.5");
  });

  it("leaves a better score, and the baseline itself, without accent", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => compareReply([row([run(0.5)], [run(1)])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).queryByText(/worse/)).toBeNull();
  });

  it("reads a higher score as worse when lower is better for that key", async () => {
    renderApp(
      BOTH,
      routes({
        "GET /feedback-configs": () => ({
          items: [
            {
              feedback_key: "correct",
              config: { type: "continuous" },
              is_lower_score_better: true,
              created_at: "2026-11-01T00:00:00.000000Z",
              modified_at: "2026-11-01T00:00:00.000000Z",
            },
          ],
        }),
        "POST /experiments/compare": () => compareReply([row([run(0.5)], [run(1)])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    await within(table).findByText(/worse/);
    const worse = within(table).getByText("1").parentElement as HTMLElement;
    expect(worse.className).toContain("text-accent");
  });

  it("compares a boolean as 1 or 0", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => compareReply([row([run(true)], [run(false)])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const worse = within(table).getByText("false").parentElement as HTMLElement;
    expect(worse.className).toContain("text-accent");
  });

  it("reads no run where an experiment has none for the example", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => compareReply([row([run(1)], [])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByText("no run")).toBeTruthy();
  });

  it("does not say worse before the directions of the keys are known", async () => {
    let answer: (reply: { items: Schemas["FeedbackConfig"][] }) => void = () => {};
    renderApp(
      BOTH,
      routes({
        "GET /feedback-configs": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).queryByText(/worse/)).toBeNull();
    expect(screen.getByText("Reading which scores are better when lower ...")).toBeTruthy();
    await act(async () => answer({ items: [] }));
    expect(await within(table).findByText(/worse/)).toBeTruthy();
  });
});

describe("a failure", () => {
  it("says a 400 in place and offers to remove each id", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          new ApiFailure(400, "invalid", "must name experiments on one dataset", {
            details: { field: "experiment_ids" },
          }),
      }),
    );
    expect(await screen.findByText("must name experiments on one dataset")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: `Remove ${OTHER_ID} from the comparison` }),
    ).toBeTruthy();
  });

  it("wraps an id that would otherwise widen the page", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          new ApiFailure(400, "invalid", "must name experiments on one dataset"),
      }),
    );
    const remove = await screen.findByRole("button", {
      name: `Remove ${OTHER_ID} from the comparison`,
    });
    const id = within(remove.parentElement as HTMLElement).getByText(OTHER_ID);
    expect(id.className).toContain("wrap-anywhere");
  });

  it("names the experiment that is gone on a 404, and drops it", async () => {
    let gone = true;
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          gone
            ? new ApiFailure(404, "not_found", "experiment not found")
            : compareReply([row([run(1)], [run(1)])]),
        "GET /experiments/{experiment_id}": (request) =>
          request.path.endsWith(OTHER_ID)
            ? new ApiFailure(404, "not_found", "experiment not found")
            : baseline(),
      }),
    );
    const removeOther = await screen.findByRole("button", {
      name: `Remove ${OTHER_ID} from the comparison`,
    });
    expect(
      screen.queryByRole("button", { name: `Remove ${EXPERIMENT_ID} from the comparison` }),
    ).toBeNull();
    gone = false;
    fireEvent.click(removeOther);
    await waitFor(() =>
      expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
        experiment_ids: [EXPERIMENT_ID],
      }),
    );
  });

  it("keeps rows on a failed Refresh, and says they may be stale", async () => {
    let first = true;
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => {
          if (first) {
            first = false;
            return compareReply([row([run(1)], [run(1)])]);
          }
          return new ApiFailure(500, "internal", "boom");
        },
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByText("What is shown may be out of date.")).toBeTruthy();
    expect(within(table).getAllByRole("row").length).toBeGreaterThan(1);
  });
});

describe("the directions of the keys", () => {
  it("keeps the filter off until the directions are known", async () => {
    let answer: (reply: { items: Schemas["FeedbackConfig"][] }) => void = () => {};
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row([run(1)], [run(0.5)]),
            comparisonRow([run(1)], {
              example_id: "00000000-0000-4000-8000-0000000000ae",
              inputs_preview: '{"question":"the even one"}',
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
            }),
          ]),
        "GET /feedback-configs": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const toggle = screen.getByRole("button", { name: "Only worse than baseline" });
    expect(toggle.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(within(table).getByText('{"question":"the even one"}')).toBeTruthy();
    await act(async () => answer({ items: [] }));
    expect(await within(table).findByText(/worse/)).toBeTruthy();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    await waitFor(() =>
      expect(within(table).queryByText('{"question":"the even one"}')).toBeNull(),
    );
  });

  it("says a failed read in place of the wait, and reads them again on request", async () => {
    let broken = true;
    const { api } = renderApp(
      BOTH,
      routes({
        "GET /feedback-configs": () =>
          broken ? new ApiFailure(500, "internal", "boom") : { items: [] },
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText(/could not be read, so none reads as worse/)).toBeTruthy();
    expect(screen.queryByText("Reading which scores are better when lower ...")).toBeNull();
    expect(within(table).queryByText(/worse/)).toBeNull();
    const toggle = screen.getByRole("button", { name: "Only worse than baseline" });
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(api.requestsTo("GET /feedback-configs")).toHaveLength(1);
    broken = false;
    const retry = screen.getByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    expect(await within(table).findByText(/worse/)).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(toggle));
  });
});

describe("a failure with rows already on screen", () => {
  const refreshFails = (failure: ApiFailure, extra: FakeRoutes = {}) => {
    let first = true;
    return routes({
      "POST /experiments/compare": () => {
        if (first) {
          first = false;
          return compareReply([row([run(1)], [run(1)])]);
        }
        return failure;
      },
      ...extra,
    });
  };
  const notFound = () => new ApiFailure(404, "not_found", "experiment not found");

  it("names the experiment that is gone after a Refresh answered 404", async () => {
    const { api } = renderApp(
      BOTH,
      refreshFails(notFound(), {
        "GET /experiments/{experiment_id}": (request) =>
          request.path.endsWith(OTHER_ID) ? notFound() : baseline(),
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    expect(api.requestsTo("GET /experiments/{experiment_id}")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByText("What is shown may be out of date.")).toBeTruthy();
    expect(await screen.findByText("is gone")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: `Remove ${OTHER_ID} from the comparison` }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: `Remove ${EXPERIMENT_ID} from the comparison` }),
    ).toBeNull();
    expect(api.requestsTo("GET /experiments/{experiment_id}")).toHaveLength(2);
    expect(screen.getByRole("table", { name: "Comparison" })).toBeTruthy();
  });

  it("offers to remove each id after a Refresh answered 400", async () => {
    renderApp(BOTH, refreshFails(new ApiFailure(400, "invalid", "must name one dataset")));
    await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(
      await screen.findByRole("button", { name: `Remove ${OTHER_ID} from the comparison` }),
    ).toBeTruthy();
  });

  it("offers no removal after a 500, nothing being wrong with the ids", async () => {
    renderApp(BOTH, refreshFails(new ApiFailure(500, "internal", "boom")));
    await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await screen.findByText("What is shown may be out of date.");
    expect(
      screen.queryByRole("button", { name: `Remove ${OTHER_ID} from the comparison` }),
    ).toBeNull();
  });
});

describe("while an experiment runs", () => {
  it("reads a failed run with no error text as error", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1)],
              [run(null, { status: "error", outputs_preview: null, error_preview: null })],
            ),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByText("error")).toBeTruthy();
  });

  it("gives a finished run with no output preview a real word and a real target", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([row([run(1)], [run(1, { outputs_preview: null })])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const link = within(table).getByRole("link", { name: "ok" });
    expect(link.getAttribute("href")).toContain("/traces/");
    expect(link.className).toContain("min-w-11");
  });

  it("says a failed run with the word error beside its text, in accent", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1)],
              [run(null, { status: "error", error_preview: "the tool returned nothing" })],
            ),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const link = within(table).getByRole("link", { name: "error the tool returned nothing" });
    expect(link.className).toContain("text-accent");
    expect(within(link).getByText("error").className).toContain("text-accent");
  });

  it("reads a pending result as running", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([row([run(1)], [run(null, { status: "pending", outputs_preview: null })])]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByText("running")).toBeTruthy();
  });

  it("polls the running experiment's band and not the rows, which have Refresh", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const running = other({ status: "running", end_time: null });
      const { api } = renderApp(
        BOTH,
        routes({
          "POST /experiments/compare": () =>
            comparison([row([run(1)], [run(0.5)])], { experiments: [baseline(), running] }),
          "GET /experiments/{experiment_id}": () =>
            other({ status: "running", end_time: null, aggregates: aggregates({ run_count: 99 }) }),
        }),
      );
      await screen.findByRole("table", { name: "Comparison" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5100);
      });
      await waitFor(() =>
        expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(0),
      );
      const before = api.requestsTo("POST /experiments/compare").length;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(11000);
      });
      expect(api.requestsTo("POST /experiments/compare").length).toBe(before);
      expect(
        await within(screen.getByRole("region", { name: "second run" })).findByText("99"),
      ).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
      await waitFor(() =>
        expect(api.requestsTo("POST /experiments/compare").length).toBe(before + 1),
      );
    } finally {
      vi.useRealTimers();
    }
  });

  describe("a band's poll that fails", () => {
    const running = () => other({ status: "running", end_time: null });
    const pollRoutes = (failure: () => ApiFailure | Schemas["Experiment"]) =>
      routes({
        "POST /experiments/compare": () =>
          comparison([row([run(1)], [run(0.5)])], { experiments: [baseline(), running()] }),
        "GET /experiments/{experiment_id}": () => failure(),
      });

    it("keeps polling after a failure that can pass, and says the band may be stale", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      try {
        const { api } = renderApp(
          BOTH,
          pollRoutes(() => new ApiFailure(500, "internal", "boom")),
        );
        await screen.findByRole("table", { name: "Comparison" });
        await act(async () => {
          await vi.advanceTimersByTimeAsync(11000);
        });
        expect(api.requestsTo("GET /experiments/{experiment_id}").length).toBeGreaterThan(1);
        const band = screen.getByRole("region", { name: "second run" });
        expect(await within(band).findByText("What is shown may be out of date.")).toBeTruthy();
        expect(within(band).getByRole("button", { name: "Try again" })).toBeTruthy();
      } finally {
        vi.useRealTimers();
      }
    });

    it("stops polling an experiment that is gone, and says so", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      try {
        const { api } = renderApp(
          BOTH,
          pollRoutes(() => new ApiFailure(404, "not_found", "experiment not found")),
        );
        await screen.findByRole("table", { name: "Comparison" });
        await act(async () => {
          await vi.advanceTimersByTimeAsync(16000);
        });
        expect(api.requestsTo("GET /experiments/{experiment_id}")).toHaveLength(1);
        const band = screen.getByRole("region", { name: "second run" });
        expect(await within(band).findByText("What is shown may be out of date.")).toBeTruthy();
        expect(within(band).queryByRole("button", { name: "Try again" })).toBeNull();
      } finally {
        vi.useRealTimers();
      }
    });

    it("drops the note once a poll answers again", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      try {
        let broken = true;
        renderApp(
          BOTH,
          pollRoutes(() => (broken ? new ApiFailure(500, "internal", "boom") : running())),
        );
        await screen.findByRole("table", { name: "Comparison" });
        const band = screen.getByRole("region", { name: "second run" });
        await act(async () => {
          await vi.advanceTimersByTimeAsync(5100);
        });
        await within(band).findByText("What is shown may be out of date.");
        broken = false;
        await act(async () => {
          await vi.advanceTimersByTimeAsync(5100);
        });
        await waitFor(() =>
          expect(within(band).queryByText("What is shown may be out of date.")).toBeNull(),
        );
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("says when no example has a run yet, with Refresh", async () => {
    renderApp(BOTH, routes({ "POST /experiments/compare": () => compareReply([]) }));
    expect(await screen.findByText("No results yet")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeTruthy();
  });
});

describe("loading", () => {
  it("shows the standard loading state until the answer", async () => {
    let answer: (reply: Schemas["ExperimentComparison"]) => void = () => {};
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    await waitFor(() => expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1));
    expect(screen.getByText("Loading ...")).toBeTruthy();
    await act(async () => answer(compareReply([row([run(1)], [run(1)])])));
    expect(await screen.findByRole("table", { name: "Comparison" })).toBeTruthy();
  });
});

describe("large data", () => {
  it("shows the first of many repetitions and a count that expands", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1, { run_id: `${EXPERIMENT_ID.slice(0, -1)}1` })],
              [
                run(0.5, { run_id: `${OTHER_ID.slice(0, -1)}1` }),
                run(0.25, { run_id: `${OTHER_ID.slice(0, -1)}2` }),
                run(0.75, { run_id: `${OTHER_ID.slice(0, -1)}3` }),
              ],
            ),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByText("0.5")).toBeTruthy();
    expect(within(table).queryByText("0.25")).toBeNull();
    fireEvent.click(within(table).getByRole("button", { name: "3 runs of second run" }));
    const dialog = await screen.findByRole("dialog", { name: "second run, 3 runs" });
    expect(within(dialog).getByText("Run 2 of 3")).toBeTruthy();
    expect(within(dialog).getByText("0.25")).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("loads a truncated entry whole only when asked, and shows its value as stored", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1)],
              [
                comparisonRun({
                  feedback: {
                    correct: [score(null, { truncated: true, comment: "a long comm" })],
                  },
                }),
              ],
            ),
          ]),
        "GET /feedback/{feedback_id}": () => ({
          id: FEEDBACK_ID,
          target: "run",
          run_id: OTHER_ID,
          key: "correct",
          source_type: "api",
          comment: "a long comment, in full",
          value: { kept: "in full" },
          created_at: "2026-11-01T00:00:00.000000Z",
          modified_at: "2026-11-01T00:00:00.000000Z",
        }),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(api.requestsTo("GET /feedback/{feedback_id}")).toHaveLength(0);
    fireEvent.click(within(table).getByRole("button", { name: "Load correct of second run" }));
    const dialog = await screen.findByRole("dialog", { name: "second run, 1 run" });
    expect(within(dialog).getByText("a long comm")).toBeTruthy();
    const loadAll = within(dialog).getByRole("button", { name: "Load all of it" });
    loadAll.focus();
    fireEvent.click(loadAll);
    expect(await within(dialog).findByText("a long comment, in full")).toBeTruthy();
    expect(api.requestsTo("GET /feedback/{feedback_id}")).toHaveLength(1);
    expect(within(dialog).getByRole("heading", { name: "Value", level: 4 })).toBeTruthy();
    // The button went away: focus goes to what it loaded, inside the modal.
    const loaded = within(dialog).getByText("a long comment, in full").parentElement;
    await waitFor(() => expect(document.activeElement).toBe(loaded));
  });

  it("says when feedback was left out of these rows", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([row([run(1)], [run(1)])], { feedback_truncated: true }),
      }),
    );
    expect(await screen.findByText(/Some feedback was left out of these rows/)).toBeTruthy();
  });

  it("offers to load an input that is not in the preview, at the compared version", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            comparisonRow([run(1)], {
              inputs_preview: null,
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
            }),
          ]),
        "GET /datasets/{dataset_id}/examples/{example_id}": () => example(),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByText("not in the preview")).toBeTruthy();
    fireEvent.click(within(table).getByRole("button", { name: "Load the input of this example" }));
    const dialog = await screen.findByRole("dialog", { name: "Example" });
    expect(await within(dialog).findByRole("heading", { name: "Input" })).toBeTruthy();
    const read = api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}")[0];
    expect(read?.path).toContain(`/datasets/${DATASET_ID}/examples/${EXAMPLE_ID}`);
    expect(read?.query.get("version")).toBe("3");
  });

  it("says an example that is gone is not in the dataset", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            comparisonRow([run(1)], {
              inputs_preview: null,
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
            }),
          ]),
        "GET /datasets/{dataset_id}/examples/{example_id}": () =>
          new ApiFailure(404, "not_found", "example not found"),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(within(table).getByRole("button", { name: "Load the input of this example" }));
    const dialog = await screen.findByRole("dialog", { name: "Example" });
    expect(
      await within(dialog).findByText("This example is not in the dataset at this version."),
    ).toBeTruthy();
  });

  it("asks for the next cursor when the reader reaches the end of a short page", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": (request) =>
          (request.body as { cursor?: string | null }).cursor
            ? compareReply([
                comparisonRow([run(1)], {
                  example_id: "00000000-0000-4000-8000-0000000000aa",
                  results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
                }),
              ])
            : compareReply([row([run(1)], [run(1)])], { next_cursor: "next-page" }),
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    await waitFor(() =>
      expect(
        api
          .requestsTo("POST /experiments/compare")
          .some((call) => (call.body as { cursor?: string | null }).cursor === "next-page"),
      ).toBe(true),
    );
  });
});

describe("picking and shaping the comparison", () => {
  it("adds an experiment of the same dataset from the list of that dataset", async () => {
    const { api } = renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments")[0]?.query.get("dataset_id")).toBe(DATASET_ID),
    );
    const select = await screen.findByLabelText("Add an experiment");
    await within(select).findByRole("option", { name: "third run" });
    const before = api.requestsTo("POST /experiments/compare").length;
    fireEvent.change(select, { target: { value: "00000000-0000-4000-8000-0000000000fa" } });
    // A press of an arrow key on a closed select changes its value: nothing is added yet.
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(before);
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    await waitFor(() =>
      expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
        experiment_ids: [EXPERIMENT_ID, OTHER_ID, "00000000-0000-4000-8000-0000000000fa"],
      }),
    );
    expect((screen.getByLabelText("Add an experiment") as HTMLSelectElement).value).toBe("");
  });

  it("hands focus to Refresh when the tenth experiment fills the comparison", async () => {
    const nine = Array.from(
      { length: 9 },
      (_, index) => `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`,
    ).join(",");
    renderApp(`${PAGE}?ids=${nine}`, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const select = await screen.findByLabelText("Add an experiment");
    await within(select).findByRole("option", { name: "third run" });
    fireEvent.change(select, { target: { value: "00000000-0000-4000-8000-0000000000fa" } });
    const add = screen.getByRole("button", { name: "Add" });
    add.focus();
    fireEvent.click(add);
    expect(await screen.findByText("At most 10 experiments can be compared.")).toBeTruthy();
    expect(document.activeElement?.textContent).toBe("Refresh");
  });

  it("hands focus to All experiments when Keep the first 10 goes away", async () => {
    const ids = Array.from({ length: 12 }, (_, index) => `id-${index}`).join(",");
    renderApp(`${PAGE}?ids=${ids}`, routes());
    const keep = await screen.findByRole("button", { name: "Keep the first 10" });
    keep.focus();
    fireEvent.click(keep);
    await screen.findByRole("table", { name: "Comparison" });
    expect(document.activeElement).toBe(screen.getByRole("link", { name: "All experiments" }));
  });

  it("hands focus to the picker when no experiment is left to load", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "GET /experiments": (request) =>
          request.query.get("cursor")
            ? { items: [], next_cursor: null }
            : { items: [baseline(), other()], next_cursor: "more" },
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    const more = await screen.findByRole("button", { name: "Load more experiments" });
    more.focus();
    fireEvent.click(more);
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Load more experiments" })).toBeNull(),
    );
    expect(api.requestsTo("GET /experiments").at(-1)?.query.get("cursor")).toBe("more");
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByLabelText("Add an experiment")),
    );
  });

  it("adds nothing when Add is pressed with no choice", async () => {
    const { api } = renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const before = api.requestsTo("POST /experiments/compare").length;
    const add = screen.getByRole("button", { name: "Add" });
    expect(add.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(add);
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(before);
  });

  it("leaves focus on Add after adding one", async () => {
    renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const select = await screen.findByLabelText("Add an experiment");
    await within(select).findByRole("option", { name: "third run" });
    fireEvent.change(select, { target: { value: "00000000-0000-4000-8000-0000000000fa" } });
    const add = screen.getByRole("button", { name: "Add" });
    add.focus();
    fireEvent.click(add);
    await waitFor(() => expect(document.activeElement).toBe(add));
  });

  it("removes an experiment from the band and hands focus to Refresh", async () => {
    const { api } = renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const remove = screen.getByRole("button", { name: "Remove second run from the comparison" });
    remove.focus();
    fireEvent.click(remove);
    await waitFor(() =>
      expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
        experiment_ids: [EXPERIMENT_ID],
      }),
    );
    expect(document.activeElement?.textContent).toBe("Refresh");
  });

  it("names the group of score toggles, so each is not heard by its key alone", async () => {
    renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const scores = screen.getByRole("group", { name: "Scores" });
    expect(within(scores).getByRole("button", { name: "correct", pressed: true })).toBeTruthy();
  });

  it("turns a score key off through the URL's list and asks only for the rest", async () => {
    const twoKeys = () =>
      comparison([row([run(1)], [run(1)])], {
        experiments: [
          base("baseline run", EXPERIMENT_ID, {
            aggregates: aggregates({
              feedback_stats: { correct: { n: 4, avg: 0.75 }, helpful: { n: 2, avg: 0.5 } },
            }),
          }),
          other(),
        ],
      });
    const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": twoKeys }));
    await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(screen.getByRole("button", { name: "helpful", pressed: true }));
    await waitFor(() =>
      expect(
        api
          .requestsTo("POST /experiments/compare")
          .filter((call) => (call.body as { limit: number }).limit !== 1)
          .at(-1)?.body,
      ).toMatchObject({ feedback_keys: ["correct"] }),
    );
  });

  describe("the keys on offer once the answer narrows", () => {
    // As the API does: `feedback_keys` limits the rows and the aggregates alike.
    const keyStats = {
      correct: { n: 9, avg: 0.9 },
      extra: { n: 4, avg: 0.4 },
      helpful: { n: 8, avg: 0.8 },
      tone: { n: 2, avg: 0.2 },
    };
    const narrowed = (request: { body: unknown }) => {
      const keys = (request.body as { feedback_keys?: string[] }).feedback_keys;
      const feedback_stats = Object.fromEntries(
        Object.entries(keyStats).filter(([key]) => keys === undefined || keys.includes(key)),
      );
      return comparison([row([run(1)], [run(1)])], {
        experiments: [
          base("baseline run", EXPERIMENT_ID, {
            evaluator_keys: [],
            aggregates: aggregates({ feedback_stats }),
          }),
          other({ evaluator_keys: [] }),
        ],
      });
    };
    const toggles = () =>
      within(screen.getByRole("group", { name: "Scores" }))
        .getAllByRole("button")
        .map((button) => button.textContent);

    it("still offers every key after one is turned off, and turns it back on", async () => {
      const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": narrowed }));
      await screen.findByRole("table", { name: "Comparison" });
      expect(toggles()).toEqual(["correct", "extra", "helpful", "tone"]);
      fireEvent.click(screen.getByRole("button", { name: "helpful", pressed: true }));
      await screen.findByRole("button", { name: "helpful", pressed: false });
      await waitFor(() =>
        expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
          limit: 1,
        }),
      );
      expect(toggles()).toEqual(["correct", "extra", "helpful", "tone"]);
      fireEvent.click(screen.getByRole("button", { name: "tone", pressed: false }));
      await waitFor(() => {
        const asked = api
          .requestsTo("POST /experiments/compare")
          .map((call) => (call.body as { feedback_keys?: string[] }).feedback_keys);
        expect(asked).toContainEqual(["correct", "extra", "tone"]);
      });
    });

    it("keeps a key on offer while the read of every key is still out", async () => {
      renderApp(
        BOTH,
        routes({
          "POST /experiments/compare": (request) =>
            (request.body as { limit: number }).limit === 1
              ? new Promise(() => {})
              : narrowed(request),
        }),
      );
      await screen.findByRole("table", { name: "Comparison" });
      fireEvent.click(screen.getByRole("button", { name: "helpful", pressed: true }));
      await screen.findByRole("button", { name: "helpful", pressed: false });
      await waitFor(() =>
        expect(screen.queryByText("Reading which scores are better when lower ...")).toBeNull(),
      );
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 30));
      });
      expect(toggles()).toEqual(["correct", "extra", "helpful", "tone"]);
    });

    it("reads every key once for a link that names only some", async () => {
      const { api } = renderApp(
        `${BOTH}&keys=correct`,
        routes({ "POST /experiments/compare": narrowed }),
      );
      await screen.findByRole("table", { name: "Comparison" });
      await screen.findByRole("button", { name: "tone", pressed: false });
      expect(toggles()).toEqual(["correct", "extra", "helpful", "tone"]);
      const whole = api
        .requestsTo("POST /experiments/compare")
        .filter((call) => (call.body as { limit: number }).limit === 1);
      expect(whole).toHaveLength(1);
      expect(whole[0]?.body).not.toHaveProperty("feedback_keys");
    });

    it("says when the keys could not all be read, and offers the read again", async () => {
      let broken = true;
      renderApp(
        `${BOTH}&keys=correct`,
        routes({
          "POST /experiments/compare": (request) =>
            broken && (request.body as { limit: number }).limit === 1
              ? new ApiFailure(500, "internal", "boom")
              : narrowed(request),
        }),
      );
      await screen.findByRole("table", { name: "Comparison" });
      expect(await screen.findByText(/may be missing from this list/)).toBeTruthy();
      expect(toggles()).toEqual(["correct"]);
      broken = false;
      fireEvent.click(screen.getByRole("button", { name: "Try again" }));
      await screen.findByRole("button", { name: "tone", pressed: false });
      expect(screen.queryByText(/may be missing from this list/)).toBeNull();
    });
  });

  describe("the next page, under the filter", () => {
    const EVEN_ID = "00000000-0000-4000-8000-0000000000e";
    /** `count` rows, the first `worse` of them worse; every page but `lastPage` has a next. */
    const pageOf = (page: number, count: number, worse: number, lastPage: number) =>
      compareReply(
        Array.from({ length: count }, (_, index) => {
          const id = `${EVEN_ID}${String(page * 100 + index).padStart(3, "0")}`;
          const second = index < worse ? [run(0.5)] : [run(1)];
          return comparisonRow([run(1)], {
            example_id: id,
            results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: second },
          });
        }),
        { next_cursor: page < lastPage ? `page-${page + 1}` : null },
      );
    const loadedCount = () =>
      within(screen.getByRole("region", { name: "Results" })).getAllByRole("status")[0]
        ?.textContent;
    const answer =
      (count: number, worse: number, lastPage: number) => (request: { body: unknown }) => {
        const cursor = (request.body as { cursor?: string | null }).cursor;
        return pageOf(cursor ? Number(cursor.slice(5)) : 0, count, worse, lastPage);
      };

    it("does not walk the pages after a scroll, however few rows the filter keeps", async () => {
      const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": answer(30, 14, 9) }));
      const table = await screen.findByRole("table", { name: "Comparison" });
      await within(table).findAllByText(/worse/);
      fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
      await waitFor(() => expect(loadedCount()).toContain("14 of 30 loaded rows"));
      const scroller = table.parentElement as HTMLElement;
      act(() => {
        scroller.scrollTop = 44;
        fireEvent.scroll(scroller);
      });
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 100));
      });
      expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
      expect(screen.queryByText("More below")).toBeNull();
    });

    it("loads the next page only from Load more rows, when the kept rows fit in view", async () => {
      const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": answer(30, 2, 1) }));
      const table = await screen.findByRole("table", { name: "Comparison" });
      await within(table).findAllByText(/worse/);
      fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
      const more = await screen.findByRole("button", { name: "Load more rows" });
      expect(api.requestsTo("POST /experiments/compare")).toHaveLength(1);
      expect(screen.queryByText("More below")).toBeNull();
      more.focus();
      fireEvent.click(more);
      await waitFor(() =>
        expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
          cursor: "page-1",
        }),
      );
      await waitFor(() =>
        expect(screen.queryByRole("button", { name: "Load more rows" })).toBeNull(),
      );
      expect(loadedCount()).toContain("4 of 60 loaded rows");
      // That was the last page, so the button went away and focus went to one that stayed.
      expect(document.activeElement?.textContent).toBe("Refresh");
    });

    it("offers Load more rows when no loaded row is worse, and keeps it in place", async () => {
      const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": answer(30, 0, 2) }));
      await screen.findByRole("table", { name: "Comparison" });
      fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
      await screen.findByText("No loaded row is worse than the baseline");
      const more = screen.getByRole("button", { name: "Load more rows" });
      fireEvent.click(more);
      await waitFor(() =>
        expect(
          api
            .requestsTo("POST /experiments/compare")
            .map((call) => (call.body as { cursor?: string | null }).cursor),
        ).toContain("page-1"),
      );
      expect(await screen.findByRole("button", { name: "Load more rows" })).toBe(more);
    });

    it("clears the filter on request and hands focus to the toggle that stays", async () => {
      renderApp(BOTH, routes({ "POST /experiments/compare": answer(30, 0, 0) }));
      await screen.findByRole("table", { name: "Comparison" });
      const toggle = screen.getByRole("button", { name: "Only worse than baseline" });
      fireEvent.click(toggle);
      await screen.findByText("No loaded row is worse than the baseline");
      expect(screen.queryByRole("button", { name: "Load more rows" })).toBeNull();
      const clear = screen.getByRole("button", { name: "Clear filters" });
      clear.focus();
      fireEvent.click(clear);
      await screen.findByRole("table", { name: "Comparison" });
      expect(toggle.getAttribute("aria-pressed")).toBe("false");
      expect(document.activeElement).toBe(toggle);
    });

    it("goes back to loading on scroll when the filter is turned off", async () => {
      const { api } = renderApp(BOTH, routes({ "POST /experiments/compare": answer(30, 2, 1) }));
      const table = await screen.findByRole("table", { name: "Comparison" });
      await within(table).findAllByText(/worse/);
      fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
      await screen.findByRole("button", { name: "Load more rows" });
      fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
      await waitFor(() =>
        expect(screen.queryByRole("button", { name: "Load more rows" })).toBeNull(),
      );
      const scroller = table.parentElement as HTMLElement;
      act(() => {
        scroller.scrollTop = 44 * 20;
        fireEvent.scroll(scroller);
      });
      await waitFor(() =>
        expect(
          api
            .requestsTo("POST /experiments/compare")
            .some((call) => (call.body as { cursor?: string | null }).cursor === "page-1"),
        ).toBe(true),
      );
    });
  });

  it("filters loaded rows to the worse ones and says it covers only those", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row([run(1)], [run(0.5)]),
            comparisonRow([run(1)], {
              example_id: "00000000-0000-4000-8000-0000000000ab",
              inputs_preview: '{"question":"the even one"}',
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
            }),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    await within(table).findByText(/worse/);
    expect(within(table).getByText('{"question":"the even one"}')).toBeTruthy();
    const toggle = screen.getByRole("button", { name: "Only worse than baseline" });
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(within(table).queryByText('{"question":"the even one"}')).toBeNull(),
    );
    expect(screen.getByText(/cover loaded rows only/)).toBeTruthy();
    // Pressed reads like the other toggles: accent is for what is wrong, and this is not.
    expect(toggle.className).toContain("aria-pressed:bg-sel");
    expect(toggle.className).not.toContain("accent");
  });

  it("sorts loaded rows by a score column, with those without a score last", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row([run(1)], [run(0.5)]),
            comparisonRow([run(1)], {
              example_id: "00000000-0000-4000-8000-0000000000ac",
              inputs_preview: '{"question":"the second"}',
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(0.25)] },
            }),
            comparisonRow([run(1)], {
              example_id: "00000000-0000-4000-8000-0000000000ad",
              inputs_preview: '{"question":"no score"}',
              results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(null)] },
            }),
          ]),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    fireEvent.click(within(table).getByRole("button", { name: "correct, second run" }));
    await waitFor(() => {
      const rows = within(table).getAllByRole("row");
      expect(rows[1]?.textContent).toContain("the second");
      expect(rows[3]?.textContent).toContain("no score");
    });
  });
});

describe("what the plan states, pinned", () => {
  const sized = (keys: string[]) => ({
    feedback_stats: Object.fromEntries(keys.map((key, index) => [key, { n: 9 - index, avg: 0.5 }])),
  });

  it("makes columns of the URL's keys, and names the baseline's column", async () => {
    // Other keys in the aggregates, so a column can come only from the URL's list.
    renderApp(
      `${BOTH}&keys=helpful`,
      routes({
        "POST /experiments/compare": () =>
          comparison([row([run(1)], [run(1)])], {
            experiments: [
              base("baseline run", EXPERIMENT_ID, {
                aggregates: aggregates(sized(["correct", "helpful"])),
              }),
              other({ aggregates: aggregates(sized(["correct", "helpful"])) }),
            ],
          }),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByRole("button", { name: "helpful, baseline run" })).toBeTruthy();
    expect(within(table).queryByRole("button", { name: "correct, baseline run" })).toBeNull();
    expect(
      within(table).getByRole("columnheader", { name: "baseline run (baseline)" }),
    ).toBeTruthy();
  });

  it("offers a key that only an evaluator names", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          comparison([row([run(1)], [run(1)])], {
            experiments: [
              base("baseline run", EXPERIMENT_ID, { evaluator_keys: ["clarity"] }),
              other(),
            ],
          }),
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    expect(screen.getByRole("button", { name: "clarity", pressed: false })).toBeTruthy();
  });

  it("refuses to turn off the last key, which the URL could not say", async () => {
    const { api, router } = renderApp(`${BOTH}&keys=correct`, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const only = screen.getByRole("button", { name: "correct", pressed: true });
    const before = api.requestsTo("POST /experiments/compare").length;
    fireEvent.click(only);
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(before);
    expect(screen.getByRole("button", { name: "correct", pressed: true })).toBeTruthy();
    expect(router.state.location.search).toMatchObject({ keys: "correct" });
  });

  it("reads getExperiment only after a 404, and not after a 400", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          new ApiFailure(400, "invalid", "must name experiments on one dataset", {
            details: { field: "experiment_ids" },
          }),
      }),
    );
    await screen.findByText("must name experiments on one dataset");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(api.requestsTo("GET /experiments/{experiment_id}")).toHaveLength(0);
  });

  it("says it is looking for which experiment is gone while the lookups run", async () => {
    let answer: (reply: Schemas["Experiment"]) => void = () => {};
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => new ApiFailure(404, "not_found", "experiment not found"),
        "GET /experiments/{experiment_id}": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    expect(await screen.findByText("Looking for which experiment is gone ...")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /from the comparison/ })).toBeNull();
    await act(async () => answer(baseline()));
  });

  it("does not offer to drop an experiment whose lookup failed with a 500", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () => new ApiFailure(404, "not_found", "experiment not found"),
        "GET /experiments/{experiment_id}": (request) =>
          request.path.endsWith(OTHER_ID)
            ? new ApiFailure(500, "internal", "boom")
            : new ApiFailure(404, "not_found", "experiment not found"),
      }),
    );
    expect(await screen.findByText("is gone")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: `Remove ${EXPERIMENT_ID} from the comparison` }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: `Remove ${OTHER_ID} from the comparison` }),
    ).toBeNull();
  });

  it("states feedback left out of a later page too", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": (request) =>
          (request.body as { cursor?: string | null }).cursor
            ? compareReply([], { feedback_truncated: true })
            : compareReply([row([run(1)], [run(1)])], { next_cursor: "next-page" }),
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    expect(await screen.findByText(/Some feedback was left out of these rows/)).toBeTruthy();
  });

  it("loads a truncated entry only when asked, inside the dialog", async () => {
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply([
            row(
              [run(1)],
              [comparisonRun({ feedback: { correct: [score(0.5, { truncated: true })] } })],
            ),
          ]),
        "GET /feedback/{feedback_id}": () => new ApiFailure(500, "internal", "not yet"),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    expect(within(table).getByRole("button", { name: "Details of second run" })).toBeTruthy();
    fireEvent.click(within(table).getByRole("button", { name: "Details of second run" }));
    const dialog = await screen.findByRole("dialog", { name: "second run, 1 run" });
    expect(within(dialog).getByRole("button", { name: "Load all of it" })).toBeTruthy();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(api.requestsTo("GET /feedback/{feedback_id}")).toHaveLength(0);
  });

  it("shows the previous rows while a changed filter reads, and the new ones after", async () => {
    let answer: ((reply: Schemas["ExperimentComparison"]) => void) | undefined;
    let first = true;
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": (request) => {
          if ((request.body as { limit: number }).limit === 1) {
            return compareReply([]);
          }
          if (first) {
            first = false;
            return comparison(
              [
                comparisonRow([run(1)], {
                  inputs_preview: '{"question":"from the first read"}',
                  results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
                }),
              ],
              {
                experiments: [
                  base("baseline run", EXPERIMENT_ID, {
                    aggregates: aggregates(sized(["correct", "helpful"])),
                  }),
                  other(),
                ],
              },
            );
          }
          return new Promise((resolve) => {
            answer = resolve;
          });
        },
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    await within(table).findByText('{"question":"from the first read"}');
    fireEvent.click(screen.getByRole("button", { name: "correct", pressed: true }));
    await waitFor(() => expect(answer).toBeDefined());
    expect(within(table).getByText('{"question":"from the first read"}')).toBeTruthy();
    await act(async () =>
      answer?.(
        compareReply([
          comparisonRow([run(1)], {
            inputs_preview: '{"question":"from the second read"}',
            results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(1)] },
          }),
        ]),
      ),
    );
    expect(await within(table).findByText('{"question":"from the second read"}')).toBeTruthy();
  });

  it("never keeps another workspace's rows while the new one reads", async () => {
    const { router } = renderApp(
      BOTH,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
        "POST /experiments/compare": (request) =>
          request.headers.get("x-workspace-id") === OTHER_WORKSPACE_ID
            ? new Promise(() => {})
            : compareReply([row([run(1)], [run(1)])]),
      }),
    );
    await screen.findByRole("table", { name: "Comparison" });
    await act(() =>
      router.history.push(
        `/w/${OTHER_WORKSPACE_ID}/experiments/compare?ids=${EXPERIMENT_ID},${OTHER_ID}`,
      ),
    );
    await screen.findByText("Loading ...");
    expect(screen.queryByRole("table", { name: "Comparison" })).toBeNull();
    expect(screen.queryByRole("region", { name: "second run" })).toBeNull();
  });

  it("does not read a band that has finished", async () => {
    const { api } = renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(api.requestsTo("GET /experiments/{experiment_id}")).toHaveLength(0);
  });

  it("does not offer the experiments already compared", async () => {
    renderApp(BOTH, routes());
    await screen.findByRole("table", { name: "Comparison" });
    const select = await screen.findByLabelText("Add an experiment");
    await within(select).findByRole("option", { name: "third run" });
    expect(within(select).queryByRole("option", { name: "second run" })).toBeNull();
  });

  it("offers no picker once ten experiments are compared", async () => {
    const ten = Array.from(
      { length: 10 },
      (_, index) => `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`,
    ).join(",");
    renderApp(`${PAGE}?ids=${ten}`, routes());
    await screen.findByRole("table", { name: "Comparison" });
    expect(await screen.findByText("At most 10 experiments can be compared.")).toBeTruthy();
    expect(screen.queryByLabelText("Add an experiment")).toBeNull();
  });

  it("does not load the next page by itself again after one failed, and retries on request", async () => {
    let failing = true;
    const { api } = renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": (request) => {
          const { cursor } = request.body as { cursor?: string | null };
          if (!cursor) {
            return compareReply([row([run(1)], [run(1)])], { next_cursor: "next-page" });
          }
          // Held long enough to render as loading: only then does a table's load effect rerun.
          return new Promise((resolve) => {
            setTimeout(
              () =>
                resolve(
                  failing
                    ? new ApiFailure(500, "internal", "boom")
                    : compareReply([], { next_cursor: null }),
                ),
              25,
            );
          });
        },
      }),
    );
    await screen.findByText("What is shown may be out of date.");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100));
    });
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(2);
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() =>
      expect(api.requestsTo("POST /experiments/compare").at(-1)?.body).toMatchObject({
        cursor: "next-page",
      }),
    );
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
    expect(api.requestsTo("POST /experiments/compare")).toHaveLength(3);
  });

  it("starts from the top after the filter or a sort changes the list", async () => {
    renderApp(
      BOTH,
      routes({
        "POST /experiments/compare": () =>
          compareReply(
            Array.from({ length: 200 }, (_, index) =>
              comparisonRow([run(1)], {
                example_id: `00000000-0000-4000-8000-${String(index).padStart(12, "1")}`,
                results: { [EXPERIMENT_ID]: [run(1)], [OTHER_ID]: [run(index % 2 ? 1 : 0.5)] },
              }),
            ),
          ),
      }),
    );
    const table = await screen.findByRole("table", { name: "Comparison" });
    const scroller = table.parentElement as HTMLElement;
    const scrollDown = () =>
      act(() => {
        scroller.scrollTop = 44 * 20;
        fireEvent.scroll(scroller);
      });
    scrollDown();
    fireEvent.click(within(table).getByRole("button", { name: "correct, second run" }));
    await waitFor(() => expect(scroller.scrollTop).toBe(0));
    scrollDown();
    await within(table).findAllByText(/worse/);
    fireEvent.click(screen.getByRole("button", { name: "Only worse than baseline" }));
    await waitFor(() => expect(scroller.scrollTop).toBe(0));
  });
});
