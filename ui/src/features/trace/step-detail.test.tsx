import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes, RawBody } from "../../test/fake-api.ts";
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

type TraceTree = components["schemas"]["TraceTree"];
type RunDetail = components["schemas"]["RunDetail"];

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const STEP = "00000000-0000-4000-8000-0000000000e1";

const tree = (runs: TraceTree["runs"]): TraceTree => ({
  trace_id: TRACE_ID,
  ...ROOTED_TRACE,
  runs,
  run_count: runs.length,
  start_time: "2026-11-07T11:58:00.000000Z",
  end_time: "2026-11-07T11:58:08.000000Z",
});

const detail = (fields: Partial<RunDetail> = {}): RunDetail => ({
  ...run({
    id: STEP,
    trace_id: TRACE_ID,
    name: "draft_reply",
    run_type: "llm",
    model: "gpt-4o-mini",
  }),
  inputs: { offloaded: false, value: { question: "Can I return shoes?" } },
  outputs: { offloaded: false, value: { answer: "Yes" } },
  ...fields,
});

const routes = (getRun: NonNullable<FakeRoutes["GET /runs/{run_id}"]>, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /traces/{trace_id}": () => tree([skeleton({ id: STEP, name: "draft_reply" })]),
    "GET /runs/{run_id}": getRun,
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    ...extra,
  }) satisfies FakeRoutes;

const panel = () => screen.findByRole("complementary", { name: "Step detail" });

const useTheClock = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

let restoreSize: () => void;

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
  restoreSize = giveElementsASize(1360, 860);
});

afterEach(() => {
  restoreSize();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("the step detail panel", () => {
  it("shows title, kind, the three facts, input and output", async () => {
    renderApp(
      TRACE,
      routes(() => detail()),
    );
    const aside = await panel();
    expect(
      await within(aside).findByRole("heading", { level: 2, name: "draft_reply" }),
    ).toBeTruthy();
    expect(within(aside).getByText(/llm/)).toBeTruthy();
    const facts = within(aside).getByText("Duration").closest("dl") as HTMLElement;
    expect(facts.textContent).toContain("3.10 s");
    expect(facts.textContent).toContain("2,874");
    expect(facts.textContent).toContain("gpt-4o-mini");
    expect(within(aside).getByRole("group", { name: "Input" }).textContent).toContain(
      "Can I return shoes?",
    );
    expect(within(aside).getByRole("group", { name: "Output" }).textContent).toContain("Yes");
  });

  it("reads the run with the trace id as a hint", async () => {
    const { api } = renderApp(
      TRACE,
      routes(() => detail()),
    );
    await panel();
    await waitFor(() => expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(1));
    expect(api.requestsTo("GET /runs/{run_id}")[0]?.query.get("trace_id")).toBe(TRACE_ID);
  });

  it("keeps a number of a payload exactly as it was sent", async () => {
    const body = JSON.stringify(detail()).replace(
      '"Can I return shoes?"',
      '{"amount": 12345678901234567890.10}',
    );
    renderApp(
      TRACE,
      routes(() => new RawBody(body)),
    );
    const aside = await panel();
    await waitFor(() =>
      expect(within(aside).getByRole("group", { name: "Input" }).textContent).toContain(
        "12345678901234567890.10",
      ),
    );
  });

  it("shows the error block with the run's error", async () => {
    renderApp(
      TRACE,
      routes(() =>
        detail({
          status: "error",
          error: { offloaded: false, value: "Timeout after 5,000 ms: policy-service" },
        }),
      ),
    );
    const aside = await panel();
    await within(aside).findByText("Timeout after 5,000 ms: policy-service");
    expect(within(aside).getByText("error")).toBeTruthy();
  });

  it("offers an offloaded value in full, stating its size, and fetches it only on request", async () => {
    const { api } = renderApp(
      TRACE,
      routes(
        () =>
          detail({
            outputs: { offloaded: true, preview: '{"answer":"Yes, you can', size_bytes: 92_160 },
          }),
        {
          "GET /runs/{run_id}/payloads/{field}": () => ({ answer: "Yes, you can return them" }),
        },
      ),
    );
    const aside = await panel();
    await within(aside).findByText('{"answer":"Yes, you can');
    const load = within(aside).getByRole("button", { name: "Load the full value, 90.0 KB" });
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(0);

    fireEvent.click(load);

    await within(aside).findByRole("group", { name: "Output" });
    const call = api.requestsTo("GET /runs/{run_id}/payloads/{field}")[0];
    expect(call?.path).toMatch(/\/outputs$/);
    expect(call?.query.get("trace_id")).toBe(TRACE_ID);
    expect(within(aside).getByRole("group", { name: "Output" }).textContent).toContain(
      "Yes, you can return them",
    );
  });

  it("offers an offloaded error in full too", async () => {
    renderApp(
      TRACE,
      routes(
        () =>
          detail({
            status: "error",
            error: { offloaded: true, preview: "Traceback (most", size_bytes: 80_000 },
          }),
        { "GET /runs/{run_id}/payloads/{field}": () => "Traceback (most recent call last)" },
      ),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: /Load the full error/ }));
    expect(await within(aside).findByText("Traceback (most recent call last)")).toBeTruthy();
  });

  it("makes the preview of an offloaded value a labelled tab stop", async () => {
    renderApp(
      TRACE,
      routes(() => detail({ outputs: { offloaded: true, preview: "start", size_bytes: 99 } })),
    );
    const aside = await panel();
    const preview = await within(aside).findByRole("group", {
      name: "Output, start of the value",
    });
    expect(preview.textContent).toBe("start");
    expect(preview.getAttribute("tabindex")).toBe("0");
  });

  it("hands the keyboard to the value when its Load button goes away", async () => {
    renderApp(
      TRACE,
      routes(() => detail({ outputs: { offloaded: true, preview: "start", size_bytes: 99 } }), {
        "GET /runs/{run_id}/payloads/{field}": () => ({ answer: "whole" }),
      }),
    );
    const aside = await panel();
    const load = await within(aside).findByRole("button", { name: "Load the full value, 99 B" });
    fireEvent.click(load);
    const output = await within(aside).findByRole("group", { name: "Output" });
    expect(document.activeElement).toBe(output.parentElement);
  });

  it("keeps the tree when a full value cannot be read, and offers to try again", async () => {
    let calls = 0;
    renderApp(
      TRACE,
      routes(() => detail({ outputs: { offloaded: true, preview: "start", size_bytes: 99 } }), {
        "GET /runs/{run_id}/payloads/{field}": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "bad blob") : { answer: "whole" };
        },
      }),
    );
    const aside = await panel();
    fireEvent.click(
      await within(aside).findByRole("button", { name: "Load the full value, 99 B" }),
    );
    await within(aside).findByText("bad blob");
    expect(screen.getByRole("treegrid")).toBeTruthy();

    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));
    await within(aside).findByRole("group", { name: "Output" });
  });
});

describe("loading and failures", () => {
  it("loads the panel by itself while the tree is on its way", async () => {
    const open = TRACE + `?step=${STEP}`;
    renderApp(
      open,
      routes(() => detail(), { "GET /traces/{trace_id}": () => new Promise(() => {}) }),
    );
    const aside = await panel();
    await within(aside).findByRole("heading", { level: 2, name: "draft_reply" });
    expect(
      within(screen.getByRole("region", { name: "Steps" })).getByText("Loading ..."),
    ).toBeTruthy();
  });

  it("loads the tree by itself while the panel is on its way", async () => {
    renderApp(
      TRACE,
      routes(() => new Promise(() => {})),
    );
    expect(await screen.findByRole("treegrid", { name: "Steps" })).toBeTruthy();
    const aside = await panel();
    await within(aside).findByText("Loading ...");
  });

  it("keeps the tree when the step cannot be read, and offers a retry", async () => {
    let calls = 0;
    renderApp(
      TRACE,
      routes(() => {
        calls += 1;
        return calls === 1 ? new ApiFailure(500, "internal", "storage down") : detail();
      }),
    );
    const aside = await panel();
    await within(aside).findByText("storage down");
    expect(screen.getByRole("treegrid")).toBeTruthy();
    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));
    await within(aside).findByRole("heading", { level: 2, name: "draft_reply" });
  });

  it("says a step outside the tree is opened on its own", async () => {
    const elsewhere = "00000000-0000-4000-8000-0000000000e9";
    renderApp(
      `${TRACE}?step=${elsewhere}`,
      routes(() => detail({ id: elsewhere, name: "far_away" })),
    );
    const aside = await panel();
    await within(aside).findByRole("heading", { level: 2, name: "far_away" });
    expect(within(aside).getByText(/not in the tree of this trace/)).toBeTruthy();
  });

  it("does not read a placeholder, and says it has not arrived", async () => {
    const placeholder = skeleton({
      id: STEP,
      name: null,
      placeholder: true,
      status: "pending",
      end_time: null,
      latency_ms: null,
    });
    const child = skeleton({ name: "orphan", depth: 1 });
    const { api } = renderApp(
      TRACE,
      routes(() => detail({ id: child.id, name: "orphan" }), {
        "GET /traces/{trace_id}": () => tree([placeholder, child]),
      }),
    );
    const aside = await panel();
    await within(aside).findByRole("heading", { level: 2, name: "orphan" });

    fireEvent.click(screen.getByRole("link", { name: "not received" }));

    await within(aside).findByRole("heading", { level: 2, name: "not received" });
    expect(within(aside).queryByText("running")).toBeNull();
    expect(api.requestsTo("GET /runs/{run_id}").map((request) => request.path)).toEqual([
      `/runs/${child.id}`,
    ]);
  });

  it("explains a repaired edge on the step it concerns", async () => {
    renderApp(
      `${TRACE}?step=${STEP}`,
      routes(() => detail(), {
        "GET /traces/{trace_id}": () => tree([skeleton({ id: STEP, name: "looped", cycle: true })]),
      }),
    );
    const aside = await panel();
    expect(await within(aside).findByText(/Cycle: displayed edge repaired/)).toBeTruthy();
  });
});

describe("a running step", () => {
  const running = () =>
    detail({
      status: "pending",
      end_time: null,
      latency_ms: null,
      outputs: undefined,
      last_received_at: "2026-11-07T11:58:05.000000Z",
    });

  it("reads running, has no output yet, and says when the last event came", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    vi.setSystemTime(new Date("2026-11-07T13:58:05.000000Z"));
    renderApp(
      TRACE,
      routes(() => running()),
    );
    const aside = await panel();
    await within(aside).findByText("No output yet");
    expect(within(aside).getByText("Duration").closest("dl")?.textContent).toContain("running");
    expect(within(aside).getByText("Last event")).toBeTruthy();
    expect(within(aside).getByText("2 h ago")).toBeTruthy();
  });

  it("polls every 3 s while pending, and stops once it finishes", async () => {
    useTheClock();
    let done = false;
    const { api } = renderApp(
      TRACE,
      routes(() => (done ? detail() : running())),
    );
    await panel();
    await screen.findByText("No output yet");
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(2);
    done = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(3);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(3);
  });

  it("says a loaded value has grown, and fetches it again only when asked", async () => {
    useTheClock();
    let size = 90_000;
    let body = "first";
    const { api } = renderApp(
      TRACE,
      routes(
        () =>
          detail({
            status: "pending",
            end_time: null,
            latency_ms: null,
            outputs: { offloaded: true, preview: "start", size_bytes: size },
          }),
        { "GET /runs/{run_id}/payloads/{field}": () => new RawBody(JSON.stringify(body)) },
      ),
    );
    const aside = await panel();
    fireEvent.click(await within(aside).findByRole("button", { name: /Load the full value/ }));
    await within(aside).findByText(/first/);
    expect(within(aside).queryByText(/has changed/)).toBeNull();

    size = 120_000;
    body = "second";
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    await within(aside).findByText("This value has changed since it was loaded.");
    expect(within(aside).getByText(/first/)).toBeTruthy();
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(1);

    fireEvent.click(within(aside).getByRole("button", { name: /Load the current value/ }));

    await within(aside).findByText(/second/);
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(2);
    expect(within(aside).queryByText(/has changed/)).toBeNull();
  });

  it("waits out Retry-After before polling the step again", async () => {
    useTheClock();
    let calls = 0;
    const { api } = renderApp(
      TRACE,
      routes(() => {
        calls += 1;
        return calls === 1
          ? running()
          : new ApiFailure(503, "busy", "busy", { headers: { "retry-after": "20" } });
      }),
    );
    await panel();
    await screen.findByText("No output yet");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    // The read and its three retries, each after 20 s.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(62_000);
    });
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(5);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    // Polling comes back only after the same wait, never at its 3 s.
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(5);
  });

  it("keeps what it had when a poll of the step fails", async () => {
    useTheClock();
    let calls = 0;
    renderApp(
      TRACE,
      routes(() => {
        calls += 1;
        return calls === 1 ? running() : new ApiFailure(500, "internal", "storage down");
      }),
    );
    await screen.findByText("No output yet");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    await waitFor(() => expect(screen.getByText(/may be out of date/)).toBeTruthy());
    expect(screen.getByText("No output yet")).toBeTruthy();
  });
});

describe("More", () => {
  const openMore = async () => {
    const aside = await panel();
    await within(aside).findByRole("heading", { level: 2 });
    fireEvent.click(within(aside).getByText("More"));
    return aside;
  };

  it("marks More as a disclosure, open or closed", async () => {
    renderApp(
      TRACE,
      routes(() => detail()),
    );
    const aside = await panel();
    const more = await within(aside).findByText("More");
    expect(more.closest("details")?.className).toContain("group");
    expect(more.className).toContain("before:content-['▸']");
    expect(more.className).toContain("group-open:before:content-['▾']");
  });

  it("holds tags, metadata from extra, usage, ids and first token time", async () => {
    renderApp(
      TRACE,
      routes(() =>
        detail({
          tags: ["ui-failed", "billing"],
          extra: { offloaded: false, value: { metadata: { region: "TR", score: 1.1 } } },
          usage_details: { input_tokens: 3 },
          otel_trace_id: "a".repeat(32),
          otel_span_id: "b".repeat(16),
          parent_run_id: "00000000-0000-4000-8000-0000000000e0",
          first_token_time: "2026-11-07T11:58:01.000000Z",
        }),
      ),
    );
    const aside = await openMore();
    expect(within(aside).getByText("ui-failed, billing")).toBeTruthy();
    expect(within(aside).getByRole("group", { name: "Metadata" }).textContent).toContain(
      '"region": "TR"',
    );
    expect(within(aside).getByRole("group", { name: "Usage" }).textContent).toContain("3");
    expect(within(aside).getByText("a".repeat(32))).toBeTruthy();
    expect(within(aside).getByText("b".repeat(16))).toBeTruthy();
    expect(within(aside).getByText("00000000-0000-4000-8000-0000000000e0")).toBeTruthy();
  });

  it("falls back to the cut index of metadata, and says so, when extra is offloaded", async () => {
    renderApp(
      TRACE,
      routes(() =>
        detail({
          metadata: { region: "TR" },
          extra: { offloaded: true, preview: "{", size_bytes: 80_000 },
        }),
      ),
    );
    const aside = await openMore();
    expect(within(aside).getByText(/cut at 1,024 bytes/)).toBeTruthy();
    expect(within(aside).getByRole("button", { name: /Load the full value/ })).toBeTruthy();
  });

  it("opens a span link in its own trace, at that run", async () => {
    const other = "00000000-0000-4000-8000-0000000000d1";
    const otherRun = "00000000-0000-4000-8000-0000000000d2";
    renderApp(
      TRACE,
      routes(() => detail({ links: [{ trace_id: other, run_id: otherRun }] })),
    );
    const aside = await openMore();
    const link = within(aside).getByRole("link", { name: otherRun });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/traces/${other}?step=${otherRun}`);
  });

  it("downloads an attachment through fetch and a temporary link", async () => {
    const create = vi.fn<() => string>(() => "blob:orrery/1");
    const revoke = vi.fn<() => void>();
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke }));
    const clicked = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    const { api } = renderApp(
      TRACE,
      routes(
        () =>
          detail({
            attachments: [
              { name: "receipt 1.pdf", content_type: "application/pdf", size_bytes: 2048 },
            ],
          }),
        { "GET /runs/{run_id}/attachments/{name}": () => new RawBody("%PDF") },
      ),
    );
    const aside = await openMore();
    fireEvent.click(within(aside).getByRole("button", { name: "Download" }));

    await waitFor(() => expect(create).toHaveBeenCalledTimes(1));
    expect(clicked).toHaveBeenCalledTimes(1);
    expect(revoke).toHaveBeenCalledTimes(1);
    expect(api.requestsTo("GET /runs/{run_id}/attachments/{name}")[0]?.path).toContain(
      "receipt%201.pdf",
    );
    expect(api.requestsTo("GET /runs/{run_id}/attachments/{name}")[0]?.query.get("trace_id")).toBe(
      TRACE_ID,
    );
    clicked.mockRestore();
  });

  it("says when an attachment cannot be downloaded", async () => {
    renderApp(
      TRACE,
      routes(
        () =>
          detail({
            attachments: [{ name: "gone.txt", content_type: "text/plain", size_bytes: 5 }],
          }),
        {
          "GET /runs/{run_id}/attachments/{name}": () =>
            new ApiFailure(404, "not_found", "no such attachment", {
              headers: { "x-request-id": "req-attachment" },
            }),
        },
      ),
    );
    const aside = await openMore();
    fireEvent.click(within(aside).getByRole("button", { name: "Download" }));
    expect(await within(aside).findByText("Not found in this workspace")).toBeTruthy();
    expect(within(aside).getByText("no such attachment")).toBeTruthy();
    expect(within(aside).getByText("req-attachment")).toBeTruthy();
  });
});
