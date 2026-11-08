import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes, RawReply } from "../../test/fake-api.ts";
import { DATASET_ID, EXAMPLE_ID, dataset, example, page } from "../../test/dataset-fixtures.ts";
import { WORKSPACE_ID, project, run, workspace } from "../../test/fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";

const EXAMPLE = `/w/${WORKSPACE_ID}/datasets/${DATASET_ID}/examples/${EXAMPLE_ID}`;

const stored = (fields: Record<string, unknown> = {}) =>
  new RawReply(
    JSON.stringify({
      id: EXAMPLE_ID,
      dataset_id: DATASET_ID,
      inputs: "@INPUTS@",
      outputs: "@OUTPUTS@",
      metadata: { owner: "qa" },
      splits: ["base", "hard"],
      source_run_id: null,
      attachments: [],
      version: 5,
      created_at: "2026-11-01T10:00:00Z",
      modified_at: "2026-11-02T10:00:00Z",
      ...fields,
    })
      .replace('"@INPUTS@"', '{"id":12345678901234567890,"t":"hi"}')
      .replace('"@OUTPUTS@"', '{"n":1.10}'),
  );

const routes = (
  getExample: NonNullable<FakeRoutes["GET /datasets/{dataset_id}/examples/{example_id}"]>,
  extra: FakeRoutes = {},
) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets/{dataset_id}/examples/{example_id}": getExample,
    ...extra,
  }) satisfies FakeRoutes;

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the example page", () => {
  it("shows payloads with their numbers as stored, and when it was read", async () => {
    renderApp(
      EXAMPLE,
      routes(() => stored()),
    );

    expect(await screen.findByText(/12345678901234567890/)).toBeTruthy();
    expect(screen.getByText(/1\.10/)).toBeTruthy();
    expect(screen.getByText("base, hard")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Inputs", level: 2 })).toBeTruthy();
    expect(screen.getByRole("region", { name: "Metadata" })).toBeTruthy();
  });

  it("first says it is loading", async () => {
    renderApp(
      EXAMPLE,
      routes(() => new Promise(() => {})),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says when the example is not in this workspace", async () => {
    renderApp(
      EXAMPLE,
      routes(() => new ApiFailure(404, "not_found", "example not found")),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Read the latest version" })).toBeNull();
  });

  it("offers the latest when the example is not in a pinned version", async () => {
    renderApp(
      `${EXAMPLE}?version=1`,
      routes(() => new ApiFailure(404, "not_found", "example not found")),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Read the latest version" }).getAttribute("href")).toBe(
      EXAMPLE,
    );
  });

  it("is read-only at a pinned version, with a link to the latest", async () => {
    const { api } = renderApp(
      `${EXAMPLE}?tag=prod`,
      routes(() => stored()),
    );

    expect(await screen.findByText(/read-only/)).toBeTruthy();
    expect(
      api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}")[0]?.query.get("tag"),
    ).toBe("prod");
    expect(screen.queryByRole("button", { name: "Edit example" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Delete example" })).toBeNull();
    expect(screen.getByRole("link", { name: "Read the latest version" }).getAttribute("href")).toBe(
      EXAMPLE,
    );
  });

  it("ignores a pin that is not valid, and stays writable", async () => {
    const { api } = renderApp(
      `${EXAMPLE}?version=abc`,
      routes(() => stored()),
    );

    expect(await screen.findByRole("button", { name: "Edit example" })).toBeTruthy();
    expect(
      api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}")[0]?.query.has("version"),
    ).toBe(false);
  });

  it("hands focus to the way back when Read the latest goes away", async () => {
    renderApp(
      `${EXAMPLE}?tag=prod`,
      routes(() => stored()),
    );

    fireEvent.click(await screen.findByRole("link", { name: "Read the latest version" }));

    expect(document.activeElement).toBe(screen.getByRole("link", { name: "Back to the dataset" }));
  });

  it("reads again when the pin goes away, and does not show the pinned read's text", async () => {
    const { api } = renderApp(
      `${EXAMPLE}?version=1`,
      routes(({ query }) =>
        query.has("version") ? stored({ version: 1 }) : stored({ version: 5 }),
      ),
    );

    fireEvent.click(await screen.findByRole("link", { name: "Read the latest version" }));

    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(2),
    );
    expect(
      api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}")[1]?.query.has("version"),
    ).toBe(false);
  });

  it("keeps the split filter of the list it was opened from", async () => {
    const { router } = renderApp(
      `${EXAMPLE}?version=1&split=hard`,
      routes(() => stored(), {
        "GET /datasets/{dataset_id}": () => dataset(),
        "GET /datasets/{dataset_id}/examples": () => page([example()], 1),
      }),
    );

    const latest = await screen.findByRole("link", { name: "Read the latest version" });
    expect(latest.getAttribute("href")).toContain("split=");
    fireEvent.click(screen.getByRole("link", { name: "Back to the dataset" }));

    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`),
    );
    expect(router.state.location.search).toEqual({ version: 1, split: ["hard"] });
  });

  it("links to the run it came from, once it knows the run's trace", async () => {
    const source = run();
    renderApp(
      EXAMPLE,
      routes(() => stored({ source_run_id: source.id }), {
        "GET /runs/{run_id}": () =>
          ({ ...source, trace_id: "00000000-0000-4000-8000-0000000000aa" }) as never,
      }),
    );

    const link = await screen.findByRole("link", { name: source.id });
    expect(link.className).toContain("min-h-11");
    expect(link.getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/00000000-0000-4000-8000-0000000000aa?step=${source.id}`,
    );
  });

  it("says from a region on the page when a refresh failed, and can read it again", async () => {
    let failing = false;
    const { queryClient } = renderApp(
      EXAMPLE,
      routes(() => (failing ? new ApiFailure(500, "internal", "broken") : stored())),
    );

    await screen.findByRole("button", { name: "Edit example" });
    const regions = new Set(document.querySelectorAll("output"));
    failing = true;
    await act(() => queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "example"] }));

    const note = await screen.findByText(/may be out of date/);
    expect(regions.has(note.closest("output")?.parentElement as HTMLOutputElement)).toBe(true);

    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.queryByText(/may be out of date/)).toBeNull());
  });

  it("still names a source run that cannot be read", async () => {
    const id = "00000000-0000-4000-8000-0000000000ab";
    renderApp(
      EXAMPLE,
      routes(() => stored({ source_run_id: id }), {
        "GET /runs/{run_id}": () => new ApiFailure(404, "not_found", "run not found"),
      }),
    );

    expect(await screen.findByText(id)).toBeTruthy();
    expect(await screen.findByText(/cannot be read/)).toBeTruthy();
  });
});

describe("attachments", () => {
  it("downloads through the client, and revokes the temporary URL", async () => {
    const created: string[] = [];
    vi.spyOn(URL, "createObjectURL").mockImplementation(() => {
      created.push("blob:1");
      return "blob:1";
    });
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const clicked = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});

    const { api } = renderApp(
      `${EXAMPLE}?version=2`,
      routes(
        () =>
          stored({
            attachments: [{ name: "a b.txt", content_type: "text/plain", size_bytes: 2048 }],
          }),
        {
          "GET /datasets/{dataset_id}/examples/{example_id}/attachments/{name}": () =>
            new RawReply("hello", "text/plain"),
        },
      ),
    );

    expect(await screen.findByText("2.0 KiB")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Download a b.txt" }));

    await waitFor(() => expect(clicked).toHaveBeenCalled());
    const request = api.requestsTo(
      "GET /datasets/{dataset_id}/examples/{example_id}/attachments/{name}",
    )[0];
    expect(request?.path).toContain("a%20b.txt");
    expect(request?.query.get("version")).toBe("2");
    expect(created).toHaveLength(1);
    await waitFor(() => expect(revoke).toHaveBeenCalledWith("blob:1"));
  });

  it("says when a download failed", async () => {
    renderApp(
      EXAMPLE,
      routes(
        () => stored({ attachments: [{ name: "f", content_type: "text/plain", size_bytes: 1 }] }),
        {
          "GET /datasets/{dataset_id}/examples/{example_id}/attachments/{name}": () =>
            new ApiFailure(404, "not_found", "attachment not found"),
        },
      ),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Download f" }));
    expect(await screen.findByText("attachment not found")).toBeTruthy();
  });
});

describe("editing", () => {
  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Edit example" }));
    return screen.findByRole("dialog", { name: "Edit example" });
  };
  const submit = (dialog: HTMLElement) =>
    fireEvent.submit(within(dialog).getByRole("form", { name: "Edit example" }));

  const updated = () => example({ id: EXAMPLE_ID, version: 6 });

  it("says it makes a new version, and starts from the digits as stored", async () => {
    renderApp(
      EXAMPLE,
      routes(() => stored()),
    );
    const dialog = await open();

    expect(within(dialog).getByText(/makes a new version/)).toBeTruthy();
    expect((within(dialog).getByLabelText("Inputs") as HTMLTextAreaElement).value).toContain(
      "12345678901234567890",
    );
  });

  it("sends an edited field as typed, and only that field", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();
    const regions = new Set(document.querySelectorAll("output"));

    fireEvent.change(within(dialog).getByLabelText("Inputs"), {
      target: { value: '{"id":12345678901234567890,"t":"bye"}' },
    });
    submit(dialog);

    await waitFor(() =>
      expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(1),
    );
    const request = api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0];
    expect(request?.headers.get("content-type")).toBe("application/merge-patch+json");
    expect(request?.rawBody).toBe('{"inputs":{"id":12345678901234567890,"t":"bye"}}');
    const saved = await screen.findByText("Saved as version 6.", { selector: "output" });
    expect(regions.has(saved as HTMLOutputElement)).toBe(true);
    await waitFor(() =>
      expect(
        api.requestsTo("GET /datasets/{dataset_id}/examples/{example_id}").length,
      ).toBeGreaterThan(1),
    );
  });

  it("clears outputs with an explicit null", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    fireEvent.change(within(dialog).getByLabelText("Outputs"), { target: { value: "" } });
    submit(dialog);

    await waitFor(() =>
      expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(1),
    );
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0]?.body).toEqual({
      outputs: null,
    });
  });

  it("sends empty metadata as an empty object", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    fireEvent.change(within(dialog).getByLabelText("Metadata"), { target: { value: "" } });
    submit(dialog);

    await waitFor(() =>
      expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(1),
    );
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0]?.rawBody).toBe(
      '{"metadata":{}}',
    );
  });

  it("changes splits from a comma separated list", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    fireEvent.change(within(dialog).getByLabelText("Splits, comma separated"), {
      target: { value: "hard, new" },
    });
    submit(dialog);

    await waitFor(() =>
      expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(1),
    );
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0]?.body).toEqual({
      splits: ["hard", "new"],
    });
  });

  it("sends nothing when nothing changed", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    submit(dialog);

    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Edit example" })).toBeNull());
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(0);
  });

  it("names the line of a mistake, and keeps what was typed", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    const inputs = within(dialog).getByLabelText("Inputs") as HTMLTextAreaElement;
    fireEvent.change(inputs, { target: { value: '{\n  "a": 1,\n}' } });
    submit(dialog);

    expect(await within(dialog).findByText(/Line 3, column 1/)).toBeTruthy();
    expect(inputs.value).toBe('{\n  "a": 1,\n}');
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(0);
  });

  it("edits the outputs of an example whose inputs are empty", async () => {
    const { api } = renderApp(
      EXAMPLE,
      routes(() => stored({ inputs: {} }), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () => updated(),
      }),
    );
    const dialog = await open();

    expect((within(dialog).getByLabelText("Inputs") as HTMLTextAreaElement).value).toBe("{}");
    fireEvent.change(within(dialog).getByLabelText("Outputs"), { target: { value: '{"n":2}' } });
    submit(dialog);

    await waitFor(() =>
      expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(1),
    );
    expect(api.requestsTo("PATCH /datasets/{dataset_id}/examples/{example_id}")[0]?.rawBody).toBe(
      '{"outputs":{"n":2}}',
    );
  });

  it("requires inputs", async () => {
    renderApp(
      EXAMPLE,
      routes(() => stored()),
    );
    const dialog = await open();

    fireEvent.change(within(dialog).getByLabelText("Inputs"), { target: { value: "" } });
    submit(dialog);

    expect(await within(dialog).findByText(/Inputs are required/)).toBeTruthy();
  });

  it("shows why the server refused, and offers Try again when that can help", async () => {
    let failing = true;
    renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : updated(),
      }),
    );
    const dialog = await open();

    fireEvent.change(within(dialog).getByLabelText("Metadata"), { target: { value: '{"a":1}' } });
    submit(dialog);

    expect(await within(dialog).findByRole("button", { name: "Try again" })).toBeTruthy();
    failing = false;
    submit(dialog);
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Edit example" })).toBeNull());
  });

  it("marks the field the server named", async () => {
    renderApp(
      EXAMPLE,
      routes(() => stored(), {
        "PATCH /datasets/{dataset_id}/examples/{example_id}": () =>
          new ApiFailure(400, "invalid_request", "must be a JSON object", {
            details: { field: "inputs" },
          }),
      }),
    );
    const dialog = await open();

    const inputs = within(dialog).getByLabelText("Inputs");
    fireEvent.change(inputs, { target: { value: '{"a":1}' } });
    submit(dialog);

    expect(await within(dialog).findByText("must be a JSON object")).toBeTruthy();
    expect(inputs.getAttribute("aria-invalid")).toBe("true");
  });
});

describe("deleting", () => {
  it("asks first, says what stays, then returns to the dataset and its filter", async () => {
    const { api, router, queryClient } = renderApp(
      `${EXAMPLE}?split=hard`,
      routes(() => stored(), {
        "DELETE /datasets/{dataset_id}/examples/{example_id}": () => undefined,
        "GET /datasets/{dataset_id}": () => dataset(),
        "GET /datasets/{dataset_id}/examples": () => page([], 4),
      }),
    );
    const versionsRead = [WORKSPACE_ID, "versions", DATASET_ID];
    queryClient.setQueryData(versionsRead, { pages: [], pageParams: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Delete example" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete example" });
    expect(within(dialog).getByText(/Earlier versions still contain it/)).toBeTruthy();
    expect(api.requestsTo("DELETE /datasets/{dataset_id}/examples/{example_id}")).toHaveLength(0);

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete example" }));
    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`),
    );
    expect(router.state.location.search).toEqual({ split: ["hard"] });
    expect(queryClient.getQueryState(versionsRead)?.isInvalidated).toBe(true);
  });
});
