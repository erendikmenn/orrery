import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes, RawReply } from "../../test/fake-api.ts";
import { DATASET_ID, dataset, example, page, version } from "../../test/dataset-fixtures.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const DATASET = `/w/${WORKSPACE_ID}/datasets/${DATASET_ID}`;

type Examples = NonNullable<FakeRoutes["GET /datasets/{dataset_id}/examples"]>;

const routes = (examples: Examples, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets/{dataset_id}": () => dataset(),
    "GET /datasets/{dataset_id}/examples": examples,
    ...extra,
  }) satisfies FakeRoutes;

/** The live regions on the page now: a region added with its text is not announced. */
const liveRegions = () => new Set(document.querySelectorAll("output"));

const reading = (text: RegExp) =>
  screen.findByText(
    (_, element) => element?.tagName === "OUTPUT" && text.test(element.textContent ?? ""),
  );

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

describe("which version the page reads", () => {
  it("says the version the response was read at", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3)),
    );

    expect(await reading(/Reading version 3, the latest/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add examples" })).toBeTruthy();
  });

  it("takes the version from the response, not from what it knew of the dataset", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 9)),
    );

    expect(await reading(/Reading version 9/)).toBeTruthy();
  });

  it("reads an older version read-only, with a link to the latest", async () => {
    const { api } = renderApp(
      `${DATASET}?version=2`,
      routes(() => page([example()], 2)),
    );

    expect(await reading(/Reading version 2, an older version, read-only/)).toBeTruthy();
    expect(api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query.get("version")).toBe(
      "2",
    );
    expect(screen.queryByRole("button", { name: "Add examples" })).toBeNull();
    const latest = await screen.findByRole("link", { name: "Read the latest (version 3)" });
    expect(latest.getAttribute("href")).toBe(DATASET);
  });

  it("reads a tag, and says so", async () => {
    const { api } = renderApp(
      `${DATASET}?tag=prod`,
      routes(() => page([example()], 1)),
    );

    expect(await reading(/Reading version 1 \(tag prod\), an older version/)).toBeTruthy();
    expect(api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query.get("tag")).toBe("prod");
  });

  it("sends only one of version, tag and as_of", async () => {
    const { api } = renderApp(
      `${DATASET}?version=2&tag=prod`,
      routes(() => page([example()], 2)),
    );

    await reading(/Reading version 2/);
    const query = api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query;
    expect(query?.has("tag")).toBe(false);
  });

  it.each([
    ["version=abc", {}],
    ["version=abc&tag=prod", { tag: "prod" }],
    ["tag=true", {}],
    ["as_of=yesterday", {}],
  ])("sends only what is valid of %s", async (typed, sent) => {
    const { api } = renderApp(
      `${DATASET}?${typed}`,
      routes(() => page([example()], 3)),
    );

    const note = await reading(/Reading version 3/);
    expect(note.textContent).not.toContain("(tag )");
    const query = api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query;
    expect(
      Object.fromEntries([...(query?.entries() ?? [])].filter(([name]) => name !== "limit")),
    ).toEqual(sent);
  });

  it("reads a split named as a bare number", async () => {
    const { api } = renderApp(
      `${DATASET}?split=5`,
      routes(() => page([example()], 3)),
    );

    await reading(/Reading version 3/);
    expect(api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query.getAll("split")).toEqual(
      ["5"],
    );
    expect(screen.getByRole("button", { name: "5" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("stays writable when a pinned read is the newest version", async () => {
    renderApp(
      `${DATASET}?version=3`,
      routes(() => page([example()], 3)),
    );

    expect(await reading(/Reading version 3\./)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add examples" })).toBeTruthy();
  });

  const heldUntil = (ready: Promise<unknown>, reply: ReturnType<typeof page>) =>
    ready.then(() => reply);
  const toPin = {
    to: "/w/$workspaceId/datasets/$datasetId",
    params: { workspaceId: WORKSPACE_ID, datasetId: DATASET_ID },
  } as const;

  it("claims no version while a new pin loads, and offers no write", async () => {
    let answer = () => {};
    const ready = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const { router } = renderApp(
      DATASET,
      routes(({ query }) =>
        query.has("as_of") ? heldUntil(ready, page([example()], 1)) : page([example()], 3),
      ),
    );
    await reading(/Reading version 3, the latest/);

    await act(() => router.navigate({ ...toPin, search: { as_of: "2026-10-01T00:00:00Z" } }));

    expect(screen.queryByText(/Reading version/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Add examples" })).toBeNull();
    expect(screen.getByRole("row", { name: /question/ })).toBeTruthy();

    answer();
    expect(await reading(/Reading version 1 .*an older version, read-only/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add examples" })).toBeNull();
  });

  it("keeps saying the version while only a filter changes", async () => {
    const { router } = renderApp(
      `${DATASET}?version=2`,
      routes(({ query }) => (query.has("split") ? new Promise(() => {}) : page([example()], 2))),
    );
    await reading(/Reading version 2/);

    await act(() => router.navigate({ ...toPin, search: { version: 2, split: ["hard"] } }));

    expect(await reading(/Reading version 2/)).toBeTruthy();
  });

  it("keeps the split when going to the latest", async () => {
    const { router } = renderApp(
      `${DATASET}?version=2&split=hard`,
      routes(() => page([example()], 2)),
    );

    fireEvent.click(await screen.findByRole("link", { name: "Read the latest (version 3)" }));

    await waitFor(() => expect(router.state.location.search).toEqual({ split: ["hard"] }));
  });

  it("drops the rows of another dataset while the next one loads", async () => {
    const other = "00000000-0000-4000-8000-0000000000d2";
    const { router } = renderApp(
      DATASET,
      routes(({ path }) => (path.includes(other) ? new Promise(() => {}) : page([example()], 3)), {
        "GET /datasets/{dataset_id}": () => dataset(),
      }),
    );
    await screen.findByRole("row", { name: /question/ });

    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/datasets/$datasetId",
        params: { workspaceId: WORKSPACE_ID, datasetId: other },
      }),
    );

    expect(screen.queryByRole("row", { name: /question/ })).toBeNull();
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("hands focus to a control that stays when Read the latest goes away", async () => {
    renderApp(
      `${DATASET}?version=2`,
      routes(() => page([example()], 2)),
    );

    fireEvent.click(await screen.findByRole("link", { name: "Read the latest (version 3)" }));

    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Versions" }));
  });

  it("hands focus on when a split named only in the URL is turned off", async () => {
    const { router } = renderApp(
      `${DATASET}?split=ghost`,
      routes(() => page([example()], 3)),
    );

    fireEvent.click(await screen.findByRole("button", { name: "ghost" }));

    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Versions" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
  });

  it("offers the latest when a version or tag is unknown", async () => {
    renderApp(
      `${DATASET}?tag=gone`,
      routes(() => new ApiFailure(404, "not_found", "dataset version not found")),
    );

    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    const latest = await screen.findByRole("link", { name: /Read the latest/ });
    expect(latest.getAttribute("href")).toBe(DATASET);
  });
});

describe("the states of the examples", () => {
  it("first says it is loading", async () => {
    renderApp(
      DATASET,
      routes(() => new Promise(() => {})),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("waits for the dataset before saying what is empty", async () => {
    let answer = () => {};
    const ready = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const { api } = renderApp(
      DATASET,
      routes(() => page([], 0), {
        "GET /datasets/{dataset_id}": () =>
          ready.then(() => dataset({ latest_version: 0, example_count: 0, splits: [] })),
      }),
    );

    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples")).toHaveLength(1),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByText("This version has no examples")).toBeNull();

    answer();
    expect(await screen.findByText("No examples yet")).toBeTruthy();
  });

  it("says when a dataset has no examples yet, and offers both ways to add some", async () => {
    renderApp(
      DATASET,
      routes(() => page([], 0), {
        "GET /datasets/{dataset_id}": () =>
          dataset({ latest_version: 0, example_count: 0, splits: [] }),
      }),
    );

    expect(await screen.findByText("No examples yet")).toBeTruthy();
    const links = screen.getAllByRole("link", { name: "Traces" });
    expect(links.some((link) => link.getAttribute("href") === `/w/${WORKSPACE_ID}`)).toBe(true);
    expect(screen.getAllByRole("button", { name: "Add examples" }).length).toBeGreaterThan(0);
  });

  it("says a time before the first version read nothing", async () => {
    renderApp(
      `${DATASET}?as_of=2020-01-01T00:00:00Z`,
      routes(() => page([], 0)),
    );

    expect(await screen.findByText("Nothing existed at this time")).toBeTruthy();
    expect(screen.getByRole("link", { name: /Read the latest/ })).toBeTruthy();
  });

  it("offers Clear filters when a split matches nothing", async () => {
    const { api } = renderApp(
      `${DATASET}?split=hard`,
      routes(() => page([], 3)),
    );

    expect(await screen.findByText("No example is in these splits")).toBeTruthy();
    expect(api.requestsTo("GET /datasets/{dataset_id}/examples")[0]?.query.getAll("split")).toEqual(
      ["hard"],
    );
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples").at(-1)?.query.has("split")).toBe(
        false,
      ),
    );
  });

  it("shows an error in place of the rows, and retries", async () => {
    let failing = true;
    renderApp(
      DATASET,
      routes(() => (failing ? new ApiFailure(500, "internal", "broken") : page([example()], 3))),
    );

    expect(await screen.findByText(/Request id/)).toBeTruthy();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await reading(/Reading version 3/)).toBeTruthy();
  });

  it("keeps the rows of a failed refresh on screen, and says they may be stale", async () => {
    let calls = 0;
    const { queryClient } = renderApp(
      DATASET,
      routes(() => {
        calls += 1;
        return calls === 1 ? page([example()], 3) : new ApiFailure(500, "internal", "broken");
      }),
    );

    await reading(/Reading version 3/);
    await act(() => queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "examples"] }));
    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("row", { name: /question/ })).toBeTruthy();
  });

  it("keeps the dataset of a failed refresh on screen, says so, and can read it again", async () => {
    let failing = false;
    const { queryClient } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /datasets/{dataset_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken") : dataset(),
      }),
    );

    await reading(/Reading version 3/);
    await screen.findByRole("heading", { name: "golden answers" });
    failing = true;
    await act(() => queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "dataset"] }));

    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("heading", { name: "golden answers" })).toBeTruthy();

    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.queryByText(/may be out of date/)).toBeNull());
  });

  it("names a dataset that is not in this workspace", async () => {
    renderApp(
      DATASET,
      routes(() => page([], 0), {
        "GET /datasets/{dataset_id}": () => new ApiFailure(404, "not_found", "dataset not found"),
      }),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All datasets" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/datasets`,
    );
  });
});

describe("the examples table", () => {
  it("cuts inputs and outputs, and links each row to its example", async () => {
    const long = example({
      id: "00000000-0000-4000-8000-0000000000e2",
      inputs: { text: "x".repeat(500) },
      outputs: null,
    });
    renderApp(
      DATASET,
      routes(() => page([long], 3)),
    );

    const row = await screen.findByRole("row", { name: /xxx/ });
    const link = within(row).getByRole("link");
    expect(link.getAttribute("href")).toBe(`${DATASET}/examples/${long.id}`);
    expect(link.textContent?.length).toBeLessThan(220);
    expect(link.textContent).toContain(" ...");
  });

  it("carries a pin into the link of a row", async () => {
    const row = example();
    renderApp(
      `${DATASET}?version=2`,
      routes(() => page([row], 2)),
    );

    const link = await screen.findByRole("link", { name: /question/ });
    expect(link.getAttribute("href")).toBe(`${DATASET}/examples/${row.id}?version=2`);
  });

  it("carries the split filter into the link of a row", async () => {
    const { router } = renderApp(
      `${DATASET}?split=hard`,
      routes(() => page([example()], 3)),
    );

    const link = await screen.findByRole("link", { name: /question/ });
    fireEvent.click(link);

    await waitFor(() => expect(router.state.location.search).toEqual({ split: ["hard"] }));
    expect(router.state.location.pathname).toContain("/examples/");
  });

  it("shows a payload's numbers exactly as stored", async () => {
    renderApp(
      DATASET,
      routes(
        () =>
          new RawReply(
            `{"items":[{"id":"00000000-0000-4000-8000-0000000000e3","dataset_id":"${DATASET_ID}","inputs":{"id":12345678901234567890},"outputs":{"n":1.10},"metadata":{},"splits":["base"],"source_run_id":null,"attachments":[],"version":3,"created_at":"2026-11-01T10:00:00Z","modified_at":"2026-11-01T10:00:00Z"}],"version":3,"next_cursor":null}`,
          ),
      ),
    );

    expect(await screen.findByText('{"id":12345678901234567890}')).toBeTruthy();
    expect(screen.getByText('{"n":1.10}')).toBeTruthy();
  });

  it("lists an example nested as deep as the server stores beside the others", async () => {
    const deep = `${'{"k":['.repeat(500)}1${"]}".repeat(500)}`;
    const stored = (id: string, inputs: string) =>
      `{"id":"00000000-0000-4000-8000-0000000000${id}","dataset_id":"${DATASET_ID}","inputs":${inputs},"outputs":null,"metadata":{},"splits":["base"],"source_run_id":null,"attachments":[],"version":3,"created_at":"2026-11-01T10:00:00Z","modified_at":"2026-11-01T10:00:00Z"}`;
    renderApp(
      DATASET,
      routes(
        () =>
          new RawReply(
            `{"items":[${stored("e4", deep)},${stored("e5", '{"plain":"row"}')}],"version":3,"next_cursor":null}`,
          ),
      ),
    );

    expect(await screen.findByRole("row", { name: /plain/ })).toBeTruthy();
    expect(screen.getByRole("row", { name: /"k"/ })).toBeTruthy();
  });

  it("reads 50 at a time, and pages by the cursor of the response", async () => {
    const { api } = renderApp(
      DATASET,
      routes(({ query }) =>
        query.get("cursor") === "more"
          ? page([example({ inputs: { n: "second page" } })], 3)
          : page([example({ inputs: { n: "first page" } })], 3, "more"),
      ),
    );

    await screen.findByRole("row", { name: /first page/ });
    expect(await screen.findByRole("row", { name: /second page/ })).toBeTruthy();
    const requests = api.requestsTo("GET /datasets/{dataset_id}/examples");
    expect(requests[0]?.query.get("limit")).toBe("50");
    expect(requests.at(-1)?.query.get("cursor")).toBe("more");
  });

  it("says from a region already on the page that a write landed between two pages", async () => {
    let answer = () => {};
    const ready = new Promise<void>((resolve) => {
      answer = resolve;
    });
    renderApp(
      DATASET,
      routes(({ query }) =>
        query.get("cursor") === "more"
          ? ready.then(() => page([example({ inputs: { n: "second" } })], 4))
          : page([example({ inputs: { n: "first" } })], 3, "more"),
      ),
    );

    await screen.findByRole("row", { name: /first/ });
    const regions = liveRegions();
    answer();

    const note = await screen.findByText(/changed while these pages were read/);
    expect(regions.has(note.closest("output") as HTMLOutputElement)).toBe(true);
  });

  it("repeats no row when an example shows up on two pages", async () => {
    const twice = example({ inputs: { n: "twice" } });
    const { api } = renderApp(
      DATASET,
      routes(({ query }) =>
        query.get("cursor") === "more" ? page([twice], 3) : page([twice], 3, "more"),
      ),
    );

    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples")).toHaveLength(2),
    );
    await waitFor(() => expect(screen.queryByText(/more to load/)).toBeNull());
    expect(screen.getAllByRole("row", { name: /twice/ })).toHaveLength(1);
  });

  it("does not ask again for a page that failed, until told to", async () => {
    let failing = true;
    const { api } = renderApp(
      DATASET,
      routes(async ({ query }) => {
        if (query.get("cursor") === "more") {
          // Long enough to render as loading, as a real request is.
          await new Promise((resolve) => setTimeout(resolve, 5));
          return failing
            ? new ApiFailure(500, "internal", "broken")
            : page([example({ inputs: { n: "second" } })], 3);
        }
        return page([example({ inputs: { n: "first" } })], 3, "more");
      }),
    );
    const nextPages = () =>
      api
        .requestsTo("GET /datasets/{dataset_id}/examples")
        .filter(({ query }) => query.get("cursor") === "more");

    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    await act(() => new Promise((resolve) => setTimeout(resolve, 30)));
    expect(nextPages()).toHaveLength(1);

    const firstPages = api.requestsTo("GET /datasets/{dataset_id}/examples").length - 1;
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("row", { name: /second/ })).toBeTruthy();
    expect(nextPages()).toHaveLength(2);
    expect(api.requestsTo("GET /datasets/{dataset_id}/examples")).toHaveLength(firstPages + 2);
  });

  it("says so when a write landed between two loaded pages, and offers Refresh", async () => {
    renderApp(
      DATASET,
      routes(({ query }) =>
        query.get("cursor") === "more"
          ? page([example({ inputs: { n: "second" } })], 4)
          : page([example({ inputs: { n: "first" } })], 3, "more"),
      ),
    );

    expect(await screen.findByText(/changed while these pages were read/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeTruthy();
  });

  it("filters by split with toggles, and shows the splits of the latest version", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3)),
    );

    const hard = await screen.findByRole("button", { name: "hard" });
    expect(hard.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(hard);
    await waitFor(() =>
      expect(
        api.requestsTo("GET /datasets/{dataset_id}/examples").at(-1)?.query.getAll("split"),
      ).toEqual(["hard"]),
    );
    expect((await screen.findByRole("button", { name: "hard" })).getAttribute("aria-pressed")).toBe(
      "true",
    );
  });
});

describe("adding examples", () => {
  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Add examples" }));
    return screen.findByRole("dialog", { name: "Add examples" });
  };
  const addedExamples = (api: ReturnType<typeof renderApp>["api"], request: number) =>
    (
      (api.requestsTo("POST /datasets/{dataset_id}/examples")[request]?.body ?? {}) as {
        examples: unknown[];
      }
    ).examples;
  const paste = (dialog: HTMLElement, text: string) =>
    fireEvent.change(within(dialog).getByLabelText("Examples"), { target: { value: text } });

  it("says how many versions it will make, and sends the text as pasted", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => ({
          version: 4,
          as_of: "2026-11-01T10:00:00Z",
          example_ids: ["00000000-0000-4000-8000-0000000000ee"],
        }),
      }),
    );

    const dialog = await open();
    const regions = liveRegions();
    paste(dialog, '{"inputs":{"big":12345678901234567890}}\n{"inputs":{"b":2}}');
    expect(
      regions.has(
        (await within(dialog).findByText(
          "This adds 2 examples and makes 1 new version.",
        )) as HTMLOutputElement,
      ),
    ).toBe(true);

    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await waitFor(() =>
      expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(1),
    );
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")[0]?.rawBody).toBe(
      '{"examples":[{"inputs":{"big":12345678901234567890}},{"inputs":{"b":2}}]}',
    );
    const added = await screen.findByText("Added 2 examples as version 4.", {
      selector: "output",
    });
    expect(regions.has(added as HTMLOutputElement)).toBe(true);
    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples").length).toBeGreaterThan(1),
    );
  });

  it("sends a batch at a time, and each makes one version", async () => {
    let next = 4;
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => ({
          version: next++,
          as_of: "2026-11-01T10:00:00Z",
          example_ids: [],
        }),
      }),
    );

    const dialog = await open();
    paste(dialog, Array.from({ length: 1001 }, (_, n) => `{"inputs":{"n":${n}}}`).join("\n"));
    expect(await within(dialog).findByText(/in 2 batches, and makes 2 new versions/)).toBeTruthy();

    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await waitFor(() =>
      expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(2),
    );
    expect(addedExamples(api, 0)).toHaveLength(1000);
    expect(
      await screen.findByText("Added 1,001 examples as version 5.", { selector: "output" }),
    ).toBeTruthy();
  });

  it("says what was added when a batch fails, and goes on from there", async () => {
    let calls = 0;
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => {
          calls += 1;
          if (calls === 2) {
            return new ApiFailure(500, "internal", "broken");
          }
          return { version: 3 + calls, as_of: "2026-11-01T10:00:00Z", example_ids: [] };
        },
      }),
    );

    const dialog = await open();
    paste(dialog, Array.from({ length: 2001 }, (_, n) => `{"inputs":{"n":${n}}}`).join("\n"));
    await within(dialog).findByText(/in 3 batches/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    expect(await within(dialog).findByText(/1 of 3 batches were added \(version 4\)/)).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Try again" })).toBeTruthy();

    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await screen.findByText(/Added 2,001 examples as version/, { selector: "output" });
    const requests = api.requestsTo("POST /datasets/{dataset_id}/examples");
    expect(requests).toHaveLength(4);
    expect(addedExamples(api, 2)[0]).toEqual(addedExamples(api, 1)[0]);
  });

  const heldBatch = () => {
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    return {
      release: () => release(),
      route: async () => {
        calls += 1;
        if (calls === 1) {
          await held;
        }
        return { version: 3 + calls, as_of: "2026-11-01T10:00:00Z", example_ids: [] };
      },
    };
  };
  const lines = (count: number) =>
    Array.from({ length: count }, (_, n) => `{"inputs":{"n":${n}}}`).join("\n");

  it("stops between batches when asked, says what landed, and can go on", async () => {
    const batch = heldBatch();
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": batch.route,
      }),
    );

    const dialog = await open();
    paste(dialog, lines(2001));
    await within(dialog).findByText(/in 3 batches/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    const regions = liveRegions();
    fireEvent.click(await within(dialog).findByRole("button", { name: "Stop after this batch" }));
    expect(await within(dialog).findByRole("button", { name: "Stopping ..." })).toBeTruthy();
    batch.release();

    const stopped = await within(dialog).findByText(/1 of 3 batches were added \(version 4\)/);
    expect(regions.has(stopped as HTMLOutputElement)).toBe(true);
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(1);
    expect(screen.queryByText(/^Added /, { selector: "output" })).toBeNull();
    expect((within(dialog).getByLabelText("Examples") as HTMLTextAreaElement).readOnly).toBe(true);

    expect(within(dialog).getByRole("button", { name: "Add the rest" })).toBeTruthy();
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await screen.findByText("Added 2,001 examples as version 6.", { selector: "output" });
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(3);
    expect(addedExamples(api, 1)[0]).toEqual({ inputs: { n: 1000 } });
  });

  it("cannot be dismissed while a batch is on its way, and offers no stop for the last", async () => {
    const batch = heldBatch();
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": batch.route,
      }),
    );

    const dialog = (await open()) as HTMLDialogElement;
    paste(dialog, lines(1));
    await within(dialog).findByText(/makes 1 new version/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await within(dialog).findByRole("button", { name: "Adding ..." });

    const cancel = within(dialog).getByRole("button", { name: "Cancel" });
    expect(cancel.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(cancel);
    expect(fireEvent(dialog, new Event("cancel", { cancelable: true }))).toBe(false);
    expect(dialog.open).toBe(true);

    batch.release();
    await screen.findByText("Added 1 example as version 4.", { selector: "output" });
  });

  it("sends no further batch once the page was left", async () => {
    const batch = heldBatch();
    const { api, router } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": batch.route,
        "GET /datasets": () => ({ items: [], next_cursor: null }),
      }),
    );

    const dialog = await open();
    paste(dialog, lines(2001));
    await within(dialog).findByText(/in 3 batches/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await within(dialog).findByRole("button", { name: "Stop after this batch" });
    await act(() =>
      router.navigate({ to: "/w/$workspaceId/datasets", params: { workspaceId: WORKSPACE_ID } }),
    );
    await screen.findByRole("heading", { name: "Datasets" });
    batch.release();

    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(1);
  });

  it("counts the versions of every try when a later batch fails again", async () => {
    let calls = 0;
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => {
          calls += 1;
          if (calls === 2 || calls === 4) {
            return new ApiFailure(500, "internal", "broken");
          }
          return { version: calls === 1 ? 4 : 5, as_of: "2026-11-01T10:00:00Z", example_ids: [] };
        },
      }),
    );

    const dialog = await open();
    paste(dialog, lines(2001));
    await within(dialog).findByText(/in 3 batches/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await within(dialog).findByText(/1 of 3 batches were added/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    expect(
      await within(dialog).findByText(/2 of 3 batches were added \(versions 4 to 5\)/),
    ).toBeTruthy();
  });

  it("keeps the text editable when nothing was added yet, and starts over", async () => {
    let calls = 0;
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(400, "invalid_request", "splits are not allowed here")
            : { version: 4, as_of: "2026-11-01T10:00:00Z", example_ids: [] };
        },
      }),
    );

    const dialog = await open();
    paste(dialog, '{"inputs":{"a":1}}');
    await within(dialog).findByText(/makes 1 new version/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    expect(await within(dialog).findByText("Nothing was added.")).toBeTruthy();

    const text = within(dialog).getByLabelText("Examples") as HTMLTextAreaElement;
    expect(text.readOnly).toBe(false);
    paste(dialog, '{"inputs":{"a":2}}');
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    await screen.findByText("Added 1 example as version 4.", { selector: "output" });
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")[1]?.rawBody).toBe(
      '{"examples":[{"inputs":{"a":2}}]}',
    );
  });

  it("warns that a batch may have landed when the server did not answer", async () => {
    let calls = 0;
    const fails = new TypeError("network down");
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => {
          calls += 1;
          if (calls === 2) {
            throw fails;
          }
          return { version: 4, as_of: "2026-11-01T10:00:00Z", example_ids: [] };
        },
      }),
    );

    const dialog = await open();
    paste(dialog, Array.from({ length: 1001 }, (_, n) => `{"inputs":{"n":${n}}}`).join("\n"));
    await within(dialog).findByText(/in 2 batches/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    expect(await within(dialog).findByText(/may have been added/)).toBeTruthy();
    expect(await within(dialog).findByText(/1 of 2 batches were added/)).toBeTruthy();
    expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(2);
  });

  it("does not claim nothing was added when the server did not answer", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => {
          throw new TypeError("network down");
        },
      }),
    );

    const dialog = await open();
    paste(dialog, '{"inputs":{"a":1}}');
    await within(dialog).findByText(/makes 1 new version/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    expect(await within(dialog).findByText(/may have been added/)).toBeTruthy();
    expect(within(dialog).queryByText("Nothing was added.")).toBeNull();
  });

  it("says what is wrong with the text before anything is sent", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3)),
    );

    const dialog = await open();
    paste(dialog, '{"inputs":1}');
    expect(
      await within(dialog).findByText("The example has inputs that are not a JSON object."),
    ).toBeTruthy();
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));
    await waitFor(() =>
      expect(api.requestsTo("POST /datasets/{dataset_id}/examples")).toHaveLength(0),
    );
  });

  it("goes to the latest after adding from a pinned read", async () => {
    const { router } = renderApp(
      `${DATASET}?version=3`,
      routes(() => page([example()], 3), {
        "POST /datasets/{dataset_id}/examples": () => ({
          version: 4,
          as_of: "2026-11-01T10:00:00Z",
          example_ids: [],
        }),
      }),
    );

    const dialog = await open();
    paste(dialog, '{"inputs":{}}');
    await within(dialog).findByText(/makes 1 new version/);
    fireEvent.submit(within(dialog).getByRole("form", { name: "Add examples" }));

    await waitFor(() => expect(router.state.location.search).toEqual({}));
  });
});

describe("the versions panel", () => {
  const versionsRoutes = (extra: FakeRoutes = {}) => ({
    "GET /datasets/{dataset_id}/versions": () => ({
      items: [version(3), version(2, ["prod"]), version(1, ["baseline"])],
      next_cursor: null,
    }),
    ...extra,
  });
  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Versions" }));
    return screen.findByRole("region", { name: "Versions" });
  };

  it("pages the versions by the cursor of the response", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /datasets/{dataset_id}/versions": ({ query }) =>
          query.get("cursor") === "more"
            ? { items: [version(1)], next_cursor: null }
            : { items: [version(3)], next_cursor: "more" },
      }),
    );

    const panel = await open();

    expect(await within(panel).findByRole("row", { name: /Version 1/ })).toBeTruthy();
    expect(api.requestsTo("GET /datasets/{dataset_id}/versions").at(-1)?.query.get("cursor")).toBe(
      "more",
    );
  });

  it("keeps the split in the link of a version", async () => {
    const { router } = renderApp(
      `${DATASET}?split=hard`,
      routes(() => page([example()], 3), versionsRoutes()),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("link", { name: "Version 2" }));

    await waitFor(() =>
      expect(router.state.location.search).toEqual({ version: 2, split: ["hard"] }),
    );
  });

  it("lists versions with their tags and links to read each one", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), versionsRoutes()),
    );

    const panel = await open();
    const row = await within(panel).findByRole("row", { name: /Version 2/ });
    expect(within(row).getByText("prod")).toBeTruthy();
    const link = within(row).getByRole("link", { name: "Version 2" });
    expect(link.getAttribute("href")).toBe(`${DATASET}?version=2`);
  });

  it("keeps a row to its height: its tags are text, and are worked in their own list", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /datasets/{dataset_id}/versions": () => ({
          items: [version(3), version(2, ["production", "staging", "canary"])],
          next_cursor: null,
        }),
      }),
    );

    const panel = await open();
    const row = await within(panel).findByRole("row", { name: /Version 2/ });
    expect(within(row).getByText("production, staging, canary")).toBeTruthy();
    expect(within(row).queryByRole("button")).toBeNull();
    expect(within(row).getAllByRole("link")).toHaveLength(1);

    const tags = within(panel).getByRole("list", { name: "Tags" });
    for (const tag of ["production", "staging", "canary"]) {
      expect(within(tags).getByRole("button", { name: `Remove tag ${tag}` })).toBeTruthy();
    }
    expect(within(tags).getAllByText("2")).toHaveLength(3);
  });

  it("reads a tag from its link, its name exact, and keeps the split", async () => {
    const { api, router } = renderApp(
      `${DATASET}?split=hard`,
      routes(() => page([example()], 3), {
        "GET /datasets/{dataset_id}/versions": () => ({
          items: [version(3), version(2, ["1.10"])],
          next_cursor: null,
        }),
      }),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("link", { name: "1.10" }));

    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples").at(-1)?.query.get("tag")).toBe(
        "1.10",
      ),
    );
    expect(router.state.location.search).toEqual({ tag: "1.10", split: ["hard"] });
  });

  it("has no list of tags when no version has one", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /datasets/{dataset_id}/versions": () => ({
          items: [version(3)],
          next_cursor: null,
        }),
      }),
    );

    const panel = await open();
    await within(panel).findByRole("row", { name: /Version 3/ });
    expect(within(panel).queryByRole("list", { name: "Tags" })).toBeNull();
  });

  it("marks the version on screen as selected", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), versionsRoutes()),
    );

    const panel = await open();
    const row = await within(panel).findByRole("row", { name: /Version 3/ });
    expect(row.getAttribute("aria-selected")).toBe("true");
  });

  it("adds a tag with its version, and encodes it", async () => {
    const { api } = renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "PUT /datasets/{dataset_id}/tags/{tag}": () => version(3, ["release/1"]),
        }),
      ),
    );

    const panel = await open();
    fireEvent.change(await within(panel).findByLabelText("Tag"), {
      target: { value: "release/1" },
    });
    fireEvent.submit(within(panel).getByRole("form", { name: "Add tag" }));

    await waitFor(() =>
      expect(api.requestsTo("PUT /datasets/{dataset_id}/tags/{tag}")).toHaveLength(1),
    );
    const request = api.requestsTo("PUT /datasets/{dataset_id}/tags/{tag}")[0];
    expect(request?.path).toContain("release%2F1");
    expect(request?.body).toEqual({ version: 3 });
    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/versions").length).toBeGreaterThan(1),
    );
  });

  it("sends a tag trimmed, and clears the field once it is added", async () => {
    const { api } = renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "PUT /datasets/{dataset_id}/tags/{tag}": () => version(3, ["rc1"]),
        }),
      ),
    );

    const panel = await open();
    const tag = (await within(panel).findByLabelText("Tag")) as HTMLInputElement;
    fireEvent.change(tag, { target: { value: "  rc1  " } });
    fireEvent.submit(within(panel).getByRole("form", { name: "Add tag" }));

    await waitFor(() => expect(tag.value).toBe(""));
    expect(api.requestsTo("PUT /datasets/{dataset_id}/tags/{tag}")[0]?.path).toMatch(
      /\/tags\/rc1$/,
    );
  });

  it("follows the version being read in the tag form, keeping a tag being typed", async () => {
    renderApp(
      DATASET,
      routes(({ query }) => page([example()], Number(query.get("version") ?? 3)), versionsRoutes()),
    );

    const panel = await open();
    const tag = await within(panel).findByLabelText("Tag");
    fireEvent.change(tag, { target: { value: "typing" } });
    expect((within(panel).getByLabelText("Version") as HTMLInputElement).value).toBe("3");

    fireEvent.click(await within(panel).findByRole("link", { name: "Version 1" }));
    await reading(/Reading version 1/);

    expect((within(panel).getByLabelText("Version") as HTMLInputElement).value).toBe("1");
    expect((within(panel).getByLabelText("Tag") as HTMLInputElement).value).toBe("typing");
  });

  it("refuses a tag of only spaces without asking the server, and marks the field", async () => {
    const { api } = renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "PUT /datasets/{dataset_id}/tags/{tag}": () => version(3),
        }),
      ),
    );

    const panel = await open();
    const tag = await within(panel).findByLabelText("Tag");
    fireEvent.change(tag, { target: { value: "   " } });
    fireEvent.submit(within(panel).getByRole("form", { name: "Add tag" }));

    expect(await within(panel).findByText("Give the tag a name.")).toBeTruthy();
    expect(tag.getAttribute("aria-invalid")).toBe("true");
    expect(api.requestsTo("PUT /datasets/{dataset_id}/tags/{tag}")).toHaveLength(0);
  });

  it("refuses the reserved tag latest without asking the server", async () => {
    const { api } = renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "PUT /datasets/{dataset_id}/tags/{tag}": () => version(3),
        }),
      ),
    );

    const panel = await open();
    fireEvent.change(await within(panel).findByLabelText("Tag"), { target: { value: "latest" } });
    fireEvent.submit(within(panel).getByRole("form", { name: "Add tag" }));

    expect(await within(panel).findByText(/reserved/)).toBeTruthy();
    expect(api.requestsTo("PUT /datasets/{dataset_id}/tags/{tag}")).toHaveLength(0);
  });

  it("removes a tag, and leaves the page on the version it was reading", async () => {
    const { api, router } = renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "DELETE /datasets/{dataset_id}/tags/{tag}": () => undefined,
        }),
      ),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Remove tag prod" }));

    await waitFor(() =>
      expect(api.requestsTo("DELETE /datasets/{dataset_id}/tags/{tag}")).toHaveLength(1),
    );
    expect(api.requestsTo("DELETE /datasets/{dataset_id}/tags/{tag}")[0]?.path).toContain(
      "/tags/prod",
    );
    expect(router.state.location.searchStr).toBe("");
    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/versions").length).toBeGreaterThan(1),
    );
  });

  it("says why a tag could not be removed, above the table", async () => {
    renderApp(
      DATASET,
      routes(
        () => page([example()], 3),
        versionsRoutes({
          "DELETE /datasets/{dataset_id}/tags/{tag}": () =>
            new ApiFailure(404, "not_found", "tag not found"),
        }),
      ),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Remove tag prod" }));
    expect(await within(panel).findByText("tag not found")).toBeTruthy();
  });

  it("reads as of a time from the form", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), versionsRoutes()),
    );

    const panel = await open();
    fireEvent.change(await within(panel).findByLabelText("Read as of a time"), {
      target: { value: "2026-11-01T10:30:00" },
    });
    fireEvent.submit(within(panel).getByRole("form", { name: "Time to read at" }));

    await waitFor(() =>
      expect(api.requestsTo("GET /datasets/{dataset_id}/examples").at(-1)?.query.get("as_of")).toBe(
        new Date("2026-11-01T10:30:00").toISOString(),
      ),
    );
  });

  it("says when there are no versions yet, without a tag form", async () => {
    renderApp(
      DATASET,
      routes(() => page([], 0), {
        "GET /datasets/{dataset_id}": () =>
          dataset({ latest_version: 0, example_count: 0, splits: [] }),
        "GET /datasets/{dataset_id}/versions": () => ({ items: [], next_cursor: null }),
      }),
    );

    const panel = await open();
    expect(await within(panel).findByText("No versions yet")).toBeTruthy();
    expect(within(panel).queryByLabelText("Tag")).toBeNull();
  });
});

describe("the experiments panel", () => {
  const experiment = (): components["schemas"]["Experiment"] => ({
    id: "00000000-0000-4000-8000-0000000000f1",
    name: "gpt-5 on golden answers",
    dataset_id: DATASET_ID,
    dataset_version: 2,
    runner: "sdk",
    status: "finished",
    start_time: "2026-11-01T10:00:00Z",
    end_time: "2026-11-01T10:05:00Z",
    metadata: {},
    repetitions: 1,
    evaluator_keys: [],
    example_count: 2,
    aggregates: { feedback: {}, run_count: 0, error_count: 0 } as never,
  });

  it("lists this dataset's experiments", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /experiments": () => ({ items: [experiment()], next_cursor: null }),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Experiments" }));
    const panel = await screen.findByRole("region", { name: "Experiments" });
    expect(
      await within(panel).findByRole("link", { name: "gpt-5 on golden answers" }),
    ).toBeTruthy();
    expect(api.requestsTo("GET /experiments")[0]?.query.get("dataset_id")).toBe(DATASET_ID);
  });

  it("says when there are none", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "GET /experiments": () => ({ items: [], next_cursor: null }),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Experiments" }));
    expect(await screen.findByText("No experiments on this dataset yet")).toBeTruthy();
    // The form opens on this dataset, not on an empty choice.
    expect(screen.getByRole("link", { name: "New experiment" }).getAttribute("href")).toContain(
      `dataset=${DATASET_ID}`,
    );
  });
});

describe("the details panel", () => {
  const details = {
    "GET /datasets/{dataset_id}": () =>
      new RawReply(
        `{"id":"${DATASET_ID}","name":"golden answers","description":"from support","data_type":"llm","inputs_schema":{"maximum":12345678901234567890},"outputs_schema":null,"metadata":{"owner":"qa"},"latest_version":3,"example_count":2,"splits":["base"],"experiment_count":0,"created_at":"2026-11-01T10:00:00Z","modified_at":"2026-11-01T10:00:00Z"}`,
      ),
  } satisfies FakeRoutes;

  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Details" }));
    return screen.findByRole("region", { name: "Details" });
  };

  it("shows stored schemas as text, and says they are not enforced", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), details),
    );

    const panel = await open();
    expect(await within(panel).findByText(/12345678901234567890/)).toBeTruthy();
    expect(within(panel).getByText("Inputs schema (stored, not enforced)")).toBeTruthy();
  });

  it("sends only what changed, as a merge patch", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        ...details,
        "PATCH /datasets/{dataset_id}": () => dataset(),
      }),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Edit dataset" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit dataset" });
    fireEvent.change(within(dialog).getByLabelText("Description"), { target: { value: "" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Edit dataset" }));

    await waitFor(() => expect(api.requestsTo("PATCH /datasets/{dataset_id}")).toHaveLength(1));
    const request = api.requestsTo("PATCH /datasets/{dataset_id}")[0];
    expect(request?.headers.get("content-type")).toBe("application/merge-patch+json");
    expect(request?.body).toEqual({ description: null });
  });

  it("keeps a schema's digits when another field is edited", async () => {
    const { api } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        ...details,
        "PATCH /datasets/{dataset_id}": () => dataset(),
      }),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Edit dataset" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit dataset" });
    const schema = within(dialog).getByLabelText("Inputs schema") as HTMLTextAreaElement;
    expect(schema.value).toContain("12345678901234567890");
    fireEvent.change(schema, { target: { value: '{"maximum": 12345678901234567890, "a": 1}' } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Edit dataset" }));

    await waitFor(() => expect(api.requestsTo("PATCH /datasets/{dataset_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /datasets/{dataset_id}")[0]?.rawBody).toContain(
      '{"maximum": 12345678901234567890, "a": 1}',
    );
  });

  it("marks a taken name", async () => {
    renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        ...details,
        "PATCH /datasets/{dataset_id}": () =>
          new ApiFailure(409, "conflict", "a dataset of the workspace has this name"),
      }),
    );

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Edit dataset" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit dataset" });
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "taken" } });
    fireEvent.submit(within(dialog).getByRole("form", { name: "Edit dataset" }));

    expect(
      await within(dialog).findByText("a dataset of the workspace has this name"),
    ).toBeTruthy();
  });

  it("asks before deleting, then goes to the list", async () => {
    const { api, router, queryClient } = renderApp(
      DATASET,
      routes(() => page([example()], 3), {
        "DELETE /datasets/{dataset_id}": () => undefined,
        "GET /datasets": () => ({ items: [], next_cursor: null }),
      }),
    );
    const anotherSearch = [WORKSPACE_ID, "datasets", { q: "other" }];
    queryClient.setQueryData(anotherSearch, { pages: [], pageParams: [] });

    const panel = await open();
    fireEvent.click(await within(panel).findByRole("button", { name: "Delete dataset" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete dataset" });
    expect(api.requestsTo("DELETE /datasets/{dataset_id}")).toHaveLength(0);
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete dataset" }));

    await waitFor(() => expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/datasets`));
    expect(queryClient.getQueryState(anotherSearch)?.isInvalidated).toBe(true);
  });
});
