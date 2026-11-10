import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
  OTHER_WORKSPACE_ID,
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";
import { rememberProject } from "../shell/last-used.ts";

type ProjectPage = components["schemas"]["ProjectPage"];
type Api = ReturnType<typeof renderApp>["api"];

const PROJECTS = `/w/${WORKSPACE_ID}/projects`;

const page = (items: ProjectPage["items"], next_cursor: string | null = null): ProjectPage => ({
  items,
  next_cursor,
});

const routes = (list: NonNullable<FakeRoutes["GET /projects"]>, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": list,
    ...extra,
  }) satisfies FakeRoutes;

/** The reads of this page; the sidebar reads the same operation with its own parameters. */
const listReads = (api: Api) =>
  api
    .requestsTo("GET /projects")
    .filter(
      (request) =>
        request.query.get("limit") === "50" && request.query.get("name_contains") !== "default",
    );

const table = () => screen.findByRole("table", { name: "Projects" });

const rowOf = async (name: string) => {
  const link = await screen.findByRole("link", { name });
  return link.closest('[role="row"]') as HTMLElement;
};

const count = () => document.querySelector("main output")?.textContent;

const nameField = () => screen.getByRole("textbox", { name: "Name" }) as HTMLInputElement;
const descriptionField = () =>
  screen.getByRole("textbox", { name: "Description" }) as HTMLInputElement;
const button = (name: string) => screen.getByRole("button", { name });
const newProject = () => button("New project");
const searchBox = () =>
  screen.getByRole("searchbox", { name: "Search projects" }) as HTMLInputElement;
const type = (input: HTMLInputElement, value: string) =>
  fireEvent.change(input, { target: { value } });

const paged = (pages: number, failAt?: number): NonNullable<FakeRoutes["GET /projects"]> => {
  const items = Array.from({ length: pages }, (_, at) =>
    Array.from({ length: 50 }, (__, index) =>
      project(
        `00000000-0000-4000-8000-${String(at * 1000 + index + 1).padStart(12, "0")}`,
        `p${at}-${index}`,
      ),
    ),
  );
  return (request) => {
    const at = Number(request.query.get("cursor") ?? 0);
    if (at === failAt) {
      return new ApiFailure(500, "internal", "the list broke");
    }
    return page(items[at] ?? [], at + 1 < pages ? String(at + 1) : null);
  };
};

const scrollToEnd = async () => {
  const scroller = (await table()).parentElement as HTMLElement;
  act(() => {
    scroller.scrollTop = 44 * 45;
    fireEvent.scroll(scroller);
  });
};

/** Fake time that still creeps forward, so `findBy` and `waitFor` keep working. */
const useTheClock = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  vi.useRealTimers();
  removeSize();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the list", () => {
  it("reads the workspace's tracing projects, 50 a page", async () => {
    const { api } = renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );

    await table();

    const read = listReads(api)[0];
    expect(read?.query.get("kind")).toBe("tracing");
    expect(read?.query.get("name_contains")).toBeNull();
    expect(read?.headers.get("x-workspace-id")).toBe(WORKSPACE_ID);
  });

  it("shows name, description, last run and created", async () => {
    const lastRun = "2026-11-07T11:58:00.000000Z";
    renderApp(
      PROJECTS,
      routes(() =>
        page([
          project(PROJECT_ID, "support bot", {
            description: "answers tickets",
            last_run_start_time: lastRun,
          }),
        ]),
      ),
    );

    const row = await rowOf("support bot");
    expect(within(row).getByText("answers tickets").getAttribute("title")).toBe("answers tickets");
    expect(row.querySelector(`time[datetime="${lastRun}"]`)).not.toBeNull();
    expect(row.querySelector('time[datetime="2026-11-01T00:00:00.000000Z"]')).not.toBeNull();
    expect(screen.getByRole("columnheader", { name: "Last run" })).toBeDefined();
  });

  it("shows a missing description and no runs as -, never as zero or now", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "quiet")])),
    );

    const row = await rowOf("quiet");
    expect(within(row).getAllByText("-")).toHaveLength(2);
    expect(row.querySelectorAll("time")).toHaveLength(1);
  });

  it("links a name to that project's traces", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project(OTHER_PROJECT_ID, "bot")])),
    );

    const link = await screen.findByRole("link", { name: "bot" });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/p/${OTHER_PROJECT_ID}/traces`);
  });

  it("lists the evaluators project like any other and never shows the reserved TTL", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "evaluators", { heartbeat_ttl_seconds: 37 })])),
    );

    const row = await rowOf("evaluators");
    expect(row.textContent).not.toContain("37");
    expect(within(row).getByRole("button", { name: "Delete evaluators" })).toBeDefined();
  });

  it("says how many are loaded in a live region, and that more can load", async () => {
    renderApp(PROJECTS, routes(paged(2)));

    await table();

    await waitFor(() => expect(count()).toBe("50 loaded, more to load"));
    expect(document.querySelector("main output")?.tagName).toBe("OUTPUT");
  });

  it("shows the toolbar's count only once it is known", async () => {
    let answer: (value: ProjectPage) => void = () => {};
    renderApp(
      PROJECTS,
      routes(
        () =>
          new Promise<ProjectPage>((resolve) => {
            answer = resolve;
          }),
      ),
    );

    await screen.findByRole("heading", { name: "Projects" });
    await screen.findByText("Loading ...");
    expect(count()).toBe("");
    act(() => answer(page([project()])));
    await waitFor(() => expect(count()).toBe("1 loaded"));
  });
});

describe("search", () => {
  it("goes to the URL and the name_contains of the query", async () => {
    const { api, router } = renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );
    await table();

    type(screen.getByRole("searchbox", { name: "Search projects" }) as HTMLInputElement, "bot");

    await waitFor(() =>
      expect(listReads(api).some((r) => r.query.get("name_contains") === "bot")).toBe(true),
    );
    expect(router.state.location.search).toEqual({ q: "bot" });
  });

  it("is read back from a shared link", async () => {
    const { api } = renderApp(
      `${PROJECTS}?q=support`,
      routes(() => page([project(PROJECT_ID, "support bot")])),
    );

    await table();

    expect(listReads(api)[0]?.query.get("name_contains")).toBe("support");
    expect(
      (screen.getByRole("searchbox", { name: "Search projects" }) as HTMLInputElement).value,
    ).toBe("support");
  });

  it("reads a hand-written number in the URL as the text it is", async () => {
    const { api } = renderApp(
      `${PROJECTS}?q=123`,
      routes(() => page([project(PROJECT_ID, "bot 123")])),
    );

    await table();

    expect(searchBox().value).toBe("123");
    expect(listReads(api)[0]?.query.get("name_contains")).toBe("123");
  });

  it.each(["true", "[1]", '{"a":1}'])("drops a hand-written ?q=%s", async (q) => {
    const { api } = renderApp(
      `${PROJECTS}?q=${encodeURIComponent(q)}`,
      routes(() => page([project()])),
    );

    await table();

    expect(searchBox().value).toBe("");
    expect(listReads(api)[0]?.query.get("name_contains")).toBeNull();
  });

  it("keeps the rows on screen while a new search is on its way", async () => {
    let answer: (value: ProjectPage) => void = () => {};
    renderApp(
      PROJECTS,
      routes((request) =>
        request.query.get("name_contains") === "bot"
          ? new Promise<ProjectPage>((resolve) => {
              answer = resolve;
            })
          : page([project(PROJECT_ID, "old row")]),
      ),
    );
    await table();

    type(screen.getByRole("searchbox", { name: "Search projects" }) as HTMLInputElement, "bot");
    await waitFor(() => expect(answer).not.toBe(undefined));
    await new Promise((resolve) => setTimeout(resolve, 350));

    expect(screen.getByRole("link", { name: "old row" })).toBeDefined();
    expect(screen.queryByText("No project matches this search")).toBeNull();
    act(() => answer(page([project(OTHER_PROJECT_ID, "bot")])));
    expect(await screen.findByRole("link", { name: "bot" })).toBeDefined();
  });
});

describe("search, across results", () => {
  it("waits for the answer before it says a new search matches nothing", async () => {
    let answer: (value: ProjectPage) => void = () => {};
    let asked = false;
    renderApp(
      `${PROJECTS}?q=nothing`,
      routes((request) => {
        if (request.query.get("name_contains") === "nothing") {
          return page([]);
        }
        asked = true;
        return new Promise<ProjectPage>((resolve) => {
          answer = resolve;
        });
      }),
    );
    await screen.findByText("No project matches this search");

    type(searchBox(), "bot");
    await waitFor(() => expect(asked).toBe(true));

    await screen.findByText("Loading ...");
    expect(screen.queryByText("No project matches this search")).toBeNull();
    await act(async () => answer(page([project(PROJECT_ID, "bot")])));
    expect(await screen.findByRole("link", { name: "bot" })).toBeDefined();
  });

  it("starts a new search's list from the top", async () => {
    renderApp(PROJECTS, routes(paged(2)));
    await table();
    await scrollToEnd();
    await waitFor(() => expect(count()).toBe("100 loaded"));
    const scroller = (await table()).parentElement as HTMLElement;
    expect(scroller.scrollTop).toBeGreaterThan(0);

    type(searchBox(), "p0");

    await waitFor(() => expect(scroller.scrollTop).toBe(0));
  });
});

describe("empty", () => {
  it("separates a search with no match, and clearing it hands focus to a control that stays", async () => {
    const { router } = renderApp(
      `${PROJECTS}?q=nothing`,
      routes((request) =>
        request.query.get("name_contains") === "nothing" ? page([]) : page([project()]),
      ),
    );

    expect(await screen.findByText("No project matches this search")).toBeDefined();
    expect(count()).toBe("0 loaded");
    fireEvent.click(button("Clear filters"));

    await table();
    expect(router.state.location.search).toEqual({});
    expect(document.activeElement).toBe(newProject());
  });

  it("says a workspace without a project has none, and how to make one", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([])),
    );

    expect(await screen.findByText("This workspace has no tracing project yet")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Clear filters" })).toBeNull();
  });
});

describe("loading", () => {
  const silent = () => new Promise<ProjectPage>(() => {});

  it("keeps the page frame and shows Loading", async () => {
    renderApp(PROJECTS, routes(silent));

    await screen.findByRole("heading", { name: "Projects" });
    expect(await screen.findByText("Loading ...")).toBeDefined();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("adds Still working when the read takes more than 5 s", async () => {
    useTheClock();
    renderApp(PROJECTS, routes(silent));
    await screen.findByRole("heading", { name: "Projects" });
    await screen.findByText("Loading ...");

    await act(() => vi.advanceTimersByTimeAsync(5000));

    expect(screen.getByText("Still working")).toBeDefined();
  });
});

describe("errors", () => {
  it("says so in place of the list, with the request id, and tries again", async () => {
    let failing = true;
    renderApp(
      PROJECTS,
      routes(() =>
        failing ? new ApiFailure(500, "internal", "the list broke") : page([project()]),
      ),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Something went wrong in orrery");
    expect(alert.textContent).toContain("req-test");
    expect(screen.getByRole("heading", { name: "Projects" })).toBeDefined();

    failing = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await table()).toBeDefined();
  });

  it("keeps the loaded rows and says they may be stale when the next page fails", async () => {
    const { api } = renderApp(PROJECTS, routes(paged(2, 1)));
    await table();

    await scrollToEnd();

    expect(await screen.findByText(/may be out of date/)).toBeDefined();
    expect(screen.getByRole("link", { name: "p0-49" })).toBeDefined();
    const reads = listReads(api).length;
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(listReads(api)).toHaveLength(reads);
  });
});

describe("a next page that fails", () => {
  /** A read that takes real time, so the table sees it start and end, as in a browser. */
  const slowly =
    (list: NonNullable<FakeRoutes["GET /projects"]>): NonNullable<FakeRoutes["GET /projects"]> =>
    async (request) => {
      await new Promise((resolve) => setTimeout(resolve, 10));
      return list(request);
    };

  it("is not asked for again until someone says so", async () => {
    const { api } = renderApp(PROJECTS, routes(slowly(paged(2, 1))));
    await table();

    await scrollToEnd();
    await screen.findByText(/may be out of date/);
    const reads = listReads(api).length;

    await new Promise((resolve) => setTimeout(resolve, 200));

    expect(listReads(api)).toHaveLength(reads);
  });

  it("reads that page again on Try again, and adds it to the rows", async () => {
    let failAt: number | undefined = 1;
    const { api } = renderApp(
      PROJECTS,
      routes((request) => paged(2, failAt)(request)),
    );
    await table();
    await scrollToEnd();
    await screen.findByText(/may be out of date/);

    failAt = undefined;
    const reads = listReads(api).length;
    fireEvent.click(button("Try again"));

    await waitFor(() => expect(count()).toBe("100 loaded"));
    expect(listReads(api)[reads]?.query.get("cursor")).toBe("1");
    expect(listReads(api)).toHaveLength(reads + 1);
  });
});

describe("running spans", () => {
  it("has none, so the list never polls", async () => {
    useTheClock();
    const { api } = renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );
    await table();
    const reads = listReads(api).length;

    await act(() => vi.advanceTimersByTimeAsync(30_000));

    expect(listReads(api)).toHaveLength(reads);
  });
});

describe("large lists", () => {
  it("reads the next page by cursor on scroll, and keeps only the rows in view", async () => {
    const { api } = renderApp(PROJECTS, routes(paged(2)));
    await table();
    const shown = within(await table()).getAllByRole("row").length;

    expect(shown).toBeLessThan(50);

    await scrollToEnd();

    await waitFor(() => expect(count()).toBe("100 loaded"));
    expect(listReads(api).at(-1)?.query.get("cursor")).toBe("1");
  });
});

describe("creating", () => {
  const open = async () => {
    await table();
    fireEvent.click(newProject());
    return nameField();
  };

  const creating = (reply: NonNullable<FakeRoutes["POST /projects"]>) =>
    routes(() => page([project()]), { "POST /projects": reply });

  it("opens a form with the focus on Name, and toggles closed", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );

    const name = await open();
    expect(document.activeElement).toBe(name);
    expect(newProject().getAttribute("aria-expanded")).toBe("true");

    fireEvent.click(newProject());

    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();
    expect(newProject().getAttribute("aria-expanded")).toBe("false");
  });

  it("sends name and description, closes, refreshes and returns the focus", async () => {
    const created = project(OTHER_PROJECT_ID, "new one");
    let items = [project()];
    const { api } = renderApp(
      PROJECTS,
      routes(() => page(items), {
        "POST /projects": () => {
          items = [created, ...items];
          return created;
        },
      }),
    );

    type(await open(), "new one");
    type(descriptionField(), "a bot");
    fireEvent.click(button("Create project"));

    await screen.findByRole("link", { name: "new one" });
    expect(api.requestsTo("POST /projects")[0]?.body).toEqual({
      name: "new one",
      description: "a bot",
    });
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();
    expect(document.activeElement).toBe(newProject());
  });

  it("leaves a blank description out, since the contract has it as a string", async () => {
    const { api } = renderApp(
      PROJECTS,
      creating(() => project(OTHER_PROJECT_ID, "just a name")),
    );

    type(await open(), "just a name");
    fireEvent.click(button("Create project"));

    await waitFor(() => expect(api.requestsTo("POST /projects")).toHaveLength(1));
    expect(api.requestsTo("POST /projects")[0]?.body).toEqual({ name: "just a name" });
  });

  it("says the name is required, to the eye and to a screen reader", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );

    const name = await open();

    expect(name.getAttribute("aria-required")).toBe("true");
    expect(name.closest("label")?.textContent).toContain("(required)");
    expect(descriptionField().getAttribute("aria-required")).toBeNull();
  });

  it("asks for a name without calling the server", async () => {
    const { api } = renderApp(
      PROJECTS,
      creating(() => project()),
    );
    const name = await open();

    fireEvent.click(button("Create project"));

    expect((await screen.findByRole("alert")).textContent).toContain("A project needs a name.");
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(api.requestsTo("POST /projects")).toHaveLength(0);
  });

  it("marks the name field on a taken name, keeps what was typed and refreshes", async () => {
    const { api } = renderApp(
      PROJECTS,
      creating(() => new ApiFailure(409, "conflict", "a project of the workspace has this name")),
    );
    const name = await open();
    type(name, "default");
    const reads = listReads(api).length;

    fireEvent.click(button("Create project"));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("a project of the workspace has this name");
    expect(alert.textContent).toContain("req-test");
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(name.getAttribute("aria-describedby")).toBe(alert.id);
    expect(document.activeElement).toBe(name);
    expect(nameField().value).toBe("default");
    await waitFor(() => expect(listReads(api).length).toBeGreaterThan(reads));
  });

  it("moves the focus to the field a refusal is about", async () => {
    const { api } = renderApp(
      PROJECTS,
      creating(() => new ApiFailure(409, "conflict", "a project of the workspace has this name")),
    );
    const name = await open();
    type(name, "default");
    descriptionField().focus();
    fireEvent.click(button("Create project"));

    await screen.findByRole("alert");
    expect(api.requestsTo("POST /projects")).toHaveLength(1);
    expect(document.activeElement).toBe(name);
  });

  it("moves the focus to the description when a 400 names it", async () => {
    renderApp(
      PROJECTS,
      creating(
        () =>
          new ApiFailure(400, "invalid_request", "too long", { details: { field: "description" } }),
      ),
    );
    type(await open(), "x");

    fireEvent.click(button("Create project"));

    await screen.findByText("too long");
    expect(document.activeElement).toBe(descriptionField());
  });

  it("marks the field a 400 names, and shows any other 400 by itself", async () => {
    let field: string | null = "description";
    renderApp(
      PROJECTS,
      creating(
        () =>
          new ApiFailure(400, "invalid_request", "too long", {
            ...(field ? { details: { field } } : {}),
          }),
      ),
    );
    type(await open(), "x");

    fireEvent.click(button("Create project"));

    await screen.findByText("too long");
    expect(descriptionField().getAttribute("aria-invalid")).toBe("true");
    expect(nameField().getAttribute("aria-invalid")).toBe("false");

    field = null;
    fireEvent.click(button("Create project"));

    await waitFor(() => expect(descriptionField().getAttribute("aria-invalid")).toBe("false"));
    expect(screen.getByText("too long")).toBeDefined();
    expect(screen.getByText("The request was refused")).toBeDefined();
  });

  it("does not retry on its own, offers Try again, and sends what the form holds then", async () => {
    let fail = true;
    const { api } = renderApp(
      PROJECTS,
      creating(() =>
        fail ? new ApiFailure(500, "internal", "broke") : project(OTHER_PROJECT_ID, "second"),
      ),
    );
    type(await open(), "first");

    fireEvent.click(button("Create project"));
    await screen.findByText("Something went wrong in orrery");
    expect(api.requestsTo("POST /projects")).toHaveLength(1);

    fail = false;
    type(nameField(), "second");
    fireEvent.click(button("Try again"));

    await waitFor(() => expect(api.requestsTo("POST /projects")).toHaveLength(2));
    expect(api.requestsTo("POST /projects")[1]?.body).toEqual({ name: "second" });
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull());
  });

  it("gives Cancel back the focus of the control that opened it", async () => {
    renderApp(
      PROJECTS,
      routes(() => page([project()])),
    );
    await open();

    fireEvent.click(button("Cancel"));

    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();
    expect(document.activeElement).toBe(newProject());
  });
});

describe("editing", () => {
  const stored = project(PROJECT_ID, "default", { description: "the old words" });
  const editing = (extra: FakeRoutes = {}) =>
    routes(() => page([stored]), {
      "GET /projects/{project_id}": () => stored,
      "PATCH /projects/{project_id}": () => stored,
      ...extra,
    });

  const open = async () => {
    const row = await rowOf("default");
    fireEvent.click(within(row).getByRole("button", { name: "Edit default" }));
    return screen.findByRole("textbox", { name: "Name" }) as Promise<HTMLInputElement>;
  };

  it("does not open the row when its button is pressed", async () => {
    const { router } = renderApp(PROJECTS, editing());

    await open();

    expect(router.state.location.pathname).toBe(PROJECTS);
  });

  it("opens with what the server holds now, with the focus on Name", async () => {
    const { api } = renderApp(
      PROJECTS,
      editing({
        "GET /projects/{project_id}": () =>
          project(PROJECT_ID, "renamed elsewhere", { description: "newer words" }),
      }),
    );

    const name = await open();

    expect(name.value).toBe("renamed elsewhere");
    expect(descriptionField().value).toBe("newer words");
    expect(document.activeElement).toBe(name);
    expect(api.requestsTo("GET /projects/{project_id}")).toHaveLength(1);
  });

  it("sends only what changed, as a merge patch, and gives the focus to New project", async () => {
    const { api } = renderApp(PROJECTS, editing());

    const name = await open();
    type(name, "renamed");
    fireEvent.click(button("Save project"));

    await waitFor(() => expect(api.requestsTo("PATCH /projects/{project_id}")).toHaveLength(1));
    const patch = api.requestsTo("PATCH /projects/{project_id}")[0];
    expect(patch?.body).toEqual({ name: "renamed" });
    expect(patch?.headers.get("content-type")).toBe("application/merge-patch+json");
    await waitFor(() => expect(document.activeElement).toBe(newProject()));
  });

  it("clears a description with an explicit null", async () => {
    const { api } = renderApp(PROJECTS, editing());

    await open();
    type(descriptionField(), "");
    fireEvent.click(button("Save project"));

    await waitFor(() => expect(api.requestsTo("PATCH /projects/{project_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /projects/{project_id}")[0]?.body).toEqual({ description: null });
  });

  it("sends nothing when nothing changed, and closes", async () => {
    const { api } = renderApp(PROJECTS, editing());

    await open();
    fireEvent.click(button("Save project"));

    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull());
    expect(api.requestsTo("PATCH /projects/{project_id}")).toHaveLength(0);
  });

  it("marks the name field when the new name is taken", async () => {
    renderApp(
      PROJECTS,
      editing({
        "PATCH /projects/{project_id}": () =>
          new ApiFailure(409, "conflict", "a project of the workspace has this name"),
      }),
    );

    const name = await open();
    type(name, "taken");
    fireEvent.click(button("Save project"));

    expect((await screen.findByRole("alert")).textContent).toContain("has this name");
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(nameField().value).toBe("taken");
  });

  it("opens no form until a retried read has answered, and diffs against that answer", async () => {
    let answer: (value: components["schemas"]["Project"]) => void = () => {};
    let reads = 0;
    const { api } = renderApp(
      PROJECTS,
      editing({
        "GET /projects/{project_id}": () => {
          reads += 1;
          return reads === 1
            ? new ApiFailure(500, "internal", "broke")
            : new Promise((resolve) => {
                answer = resolve;
              });
        },
      }),
    );
    const row = await rowOf("default");
    fireEvent.click(within(row).getByRole("button", { name: "Edit default" }));
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));

    await waitFor(() => expect(reads).toBe(2));
    await screen.findByText("Loading ...");
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();

    await act(async () => answer(project(PROJECT_ID, "default", { description: "newer words" })));
    const name = (await screen.findByRole("textbox", { name: "Name" })) as HTMLInputElement;
    expect(descriptionField().value).toBe("newer words");
    type(name, "renamed");
    fireEvent.click(button("Save project"));

    await waitFor(() => expect(api.requestsTo("PATCH /projects/{project_id}")).toHaveLength(1));
    expect(api.requestsTo("PATCH /projects/{project_id}")[0]?.body).toEqual({ name: "renamed" });
  });

  it("compares with what it opened with, not with a read that came after", async () => {
    let reads = 0;
    let failing = true;
    const { api } = renderApp(
      PROJECTS,
      editing({
        "GET /projects/{project_id}": () => {
          reads += 1;
          return reads === 1
            ? stored
            : project(PROJECT_ID, "default", { description: "another writer's" });
        },
        "PATCH /projects/{project_id}": () =>
          failing ? new ApiFailure(500, "internal", "broke") : stored,
      }),
    );

    type(await open(), "renamed");
    fireEvent.click(button("Save project"));
    await screen.findByText("Something went wrong in orrery");
    await waitFor(() => expect(reads).toBe(2));
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    failing = false;
    fireEvent.click(button("Save project"));

    await waitFor(() => expect(api.requestsTo("PATCH /projects/{project_id}")).toHaveLength(2));
    expect(api.requestsTo("PATCH /projects/{project_id}")[1]?.body).toEqual({ name: "renamed" });
  });

  it("refreshes the list after a save", async () => {
    const { api } = renderApp(PROJECTS, editing());
    type(await open(), "renamed");
    const reads = listReads(api).length;

    fireEvent.click(button("Save project"));

    await waitFor(() => expect(listReads(api).length).toBeGreaterThan(reads));
  });

  it("refreshes the list and the project on a taken name", async () => {
    const { api } = renderApp(
      PROJECTS,
      editing({
        "PATCH /projects/{project_id}": () =>
          new ApiFailure(409, "conflict", "a project of the workspace has this name"),
      }),
    );
    type(await open(), "taken");
    const reads = listReads(api).length;
    const projectReads = api.requestsTo("GET /projects/{project_id}").length;

    fireEvent.click(button("Save project"));

    await screen.findByRole("alert");
    await waitFor(() => expect(listReads(api).length).toBeGreaterThan(reads));
    await waitFor(() =>
      expect(api.requestsTo("GET /projects/{project_id}").length).toBeGreaterThan(projectReads),
    );
  });

  it("refreshes the name in the sidebar after a rename", async () => {
    let current = project(PROJECT_ID, "default", { description: "the old words" });
    rememberProject(WORKSPACE_ID, PROJECT_ID);
    renderApp(
      PROJECTS,
      routes(() => page([current]), {
        "GET /projects/{project_id}": () => current,
        "PATCH /projects/{project_id}": () => {
          current = { ...current, name: "renamed" };
          return current;
        },
      }),
    );
    await screen.findByRole("button", { name: /^Switch workspace or project.*, default$/ });

    type(await open(), "renamed");
    fireEvent.click(button("Save project"));

    expect(
      await screen.findByRole("button", { name: /^Switch workspace or project.*, renamed$/ }),
    ).toBeDefined();
  });

  it("asks the server again when it is reopened at once", async () => {
    const { api } = renderApp(PROJECTS, editing());
    await open();
    fireEvent.click(button("Cancel"));

    const name = await open();

    expect(document.activeElement).toBe(name);
    expect(api.requestsTo("GET /projects/{project_id}")).toHaveLength(2);
  });

  it("says when the project cannot be read, and Cancel returns to its row", async () => {
    renderApp(
      PROJECTS,
      editing({
        "GET /projects/{project_id}": () => new ApiFailure(404, "not_found", "no such project"),
      }),
    );
    const row = await rowOf("default");
    const edit = within(row).getByRole("button", { name: "Edit default" });
    fireEvent.click(edit);

    expect((await screen.findByRole("alert")).textContent).toContain("Not found in this workspace");
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();

    fireEvent.click(button("Cancel"));

    expect(document.activeElement).toBe(edit);
  });
});

describe("deleting", () => {
  const removing = (reply: NonNullable<FakeRoutes["DELETE /projects/{project_id}"]>) => {
    let items = [project(PROJECT_ID, "doomed")];
    return routes(() => page(items), {
      "DELETE /projects/{project_id}": (request) => {
        const answer = reply(request);
        if (!(answer instanceof ApiFailure)) {
          items = [];
        }
        return answer;
      },
    });
  };

  const open = async () => {
    const row = await rowOf("doomed");
    const remove = within(row).getByRole("button", { name: "Delete doomed" });
    fireEvent.click(remove);
    return remove;
  };

  it("says in words what the contract says, with the focus on Cancel", async () => {
    renderApp(
      PROJECTS,
      removing(() => undefined),
    );

    await open();

    const panel = screen.getByRole("region", { name: "Delete doomed?" });
    expect(panel.textContent).toContain("leaves every list at once");
    expect(panel.textContent).toContain("stay readable by run and trace id");
    expect(panel.textContent).toContain("are not deleted");
    expect(document.activeElement).toBe(button("Cancel"));
  });

  it("describes the consequence on the buttons, where the focus is", async () => {
    renderApp(
      PROJECTS,
      removing(() => undefined),
    );

    await open();

    for (const control of [button("Cancel"), button("Delete project")]) {
      const id = control.getAttribute("aria-describedby") ?? "";
      expect(document.getElementById(id)?.textContent).toContain(
        "stay readable by run and trace id",
      );
    }
  });

  it("deletes after the confirmation, drops the row and gives the focus away", async () => {
    const { api } = renderApp(
      PROJECTS,
      removing(() => undefined),
    );

    await open();
    fireEvent.click(button("Delete project"));

    await screen.findByText("This workspace has no tracing project yet");
    const request = api.requestsTo("DELETE /projects/{project_id}")[0];
    expect(request?.path).toBe(`/projects/${PROJECT_ID}`);
    expect(document.activeElement).toBe(newProject());
  });

  it("sends nothing on Cancel, and returns to the button that opened it", async () => {
    const { api } = renderApp(
      PROJECTS,
      removing(() => undefined),
    );

    const remove = await open();
    fireEvent.click(button("Cancel"));

    expect(api.requestsTo("DELETE /projects/{project_id}")).toHaveLength(0);
    expect(document.activeElement).toBe(remove);
  });

  it("says what went wrong, stays, and refreshes the list", async () => {
    const { api } = renderApp(
      PROJECTS,
      removing(() => new ApiFailure(404, "not_found", "no such project")),
    );

    await open();
    const reads = listReads(api).length;
    fireEvent.click(button("Delete project"));

    expect((await screen.findByRole("alert")).textContent).toContain("Not found in this workspace");
    expect(button("Delete project")).toBeDefined();
    await waitFor(() => expect(listReads(api).length).toBeGreaterThan(reads));
  });
});

describe("a write on its way", () => {
  /** A write that answers when the test says so. */
  const held = <Answer,>() => {
    let release: (value: Answer | ApiFailure) => void = () => {};
    return {
      reply: () =>
        new Promise<Answer | ApiFailure>((resolve) => {
          release = resolve;
        }),
      answer: (value: Answer | ApiFailure) => act(async () => release(value)),
    };
  };
  const broke = () => new ApiFailure(500, "internal", "broke");
  const waiting = (control: HTMLElement) =>
    waitFor(() => expect(control.getAttribute("aria-disabled")).toBe("true"));

  const openCreate = async () => {
    await table();
    fireEvent.click(newProject());
    type(nameField(), "new one");
    return button("Create project");
  };
  const openDelete = async () => {
    const row = await rowOf("doomed");
    fireEvent.click(within(row).getByRole("button", { name: "Delete doomed" }));
    return button("Delete project");
  };

  it("keeps the focus on Create project, says it is sending, and stays after a failure", async () => {
    const post = held<components["schemas"]["Project"]>();
    renderApp(
      PROJECTS,
      routes(() => page([project()]), { "POST /projects": post.reply }),
    );
    const create = await openCreate();
    create.focus();

    fireEvent.click(create);

    await waiting(create);
    expect(create.hasAttribute("disabled")).toBe(false);
    expect(document.activeElement).toBe(create);
    expect(screen.getByText("Sending ...")).toBeDefined();

    await post.answer(broke());

    await screen.findByText("Something went wrong in orrery");
    expect(document.activeElement).toBe(create);
    expect(create.getAttribute("aria-disabled")).toBeNull();
    expect(screen.queryByText("Sending ...")).toBeNull();
  });

  it("hands Try again's focus to Create project, also when the retry fails", async () => {
    const post = held<components["schemas"]["Project"]>();
    renderApp(
      PROJECTS,
      routes(() => page([project()]), { "POST /projects": post.reply }),
    );
    const create = await openCreate();
    fireEvent.click(create);
    await waiting(create);
    await post.answer(broke());

    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);

    await waiting(create);
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    expect(document.activeElement).toBe(create);

    await post.answer(broke());

    await screen.findByRole("button", { name: "Try again" });
    expect(document.activeElement).toBe(create);
  });

  it("sends a form once however often it is pressed", async () => {
    const post = held<components["schemas"]["Project"]>();
    const { api } = renderApp(
      PROJECTS,
      routes(() => page([project()]), { "POST /projects": post.reply }),
    );
    const create = await openCreate();

    fireEvent.click(create);
    await waiting(create);
    fireEvent.click(create);

    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo("POST /projects")).toHaveLength(1);
  });

  it("keeps the focus on Delete project, and takes it there from Try again", async () => {
    const remove = held<undefined>();
    renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "doomed")]), {
        "DELETE /projects/{project_id}": remove.reply,
      }),
    );
    const doit = await openDelete();
    doit.focus();

    fireEvent.click(doit);

    await waiting(doit);
    expect(doit.hasAttribute("disabled")).toBe(false);
    expect(document.activeElement).toBe(doit);
    expect(screen.getByText("Sending ...")).toBeDefined();

    await remove.answer(broke());
    expect(document.activeElement).toBe(doit);

    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);

    await waiting(doit);
    expect(document.activeElement).toBe(doit);
  });

  it("keeps the delete panel until the answer, since a sent write cannot be called back", async () => {
    const remove = held<undefined>();
    renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "doomed"), project(OTHER_PROJECT_ID, "other")]), {
        "DELETE /projects/{project_id}": remove.reply,
        "GET /projects/{project_id}": () => project(OTHER_PROJECT_ID, "other"),
      }),
    );
    fireEvent.click(await openDelete());
    await waiting(button("Delete project"));

    const row = await rowOf("other");
    const edit = within(row).getByRole("button", { name: "Edit other" });
    expect(button("Cancel").getAttribute("aria-disabled")).toBe("true");
    expect(edit.getAttribute("aria-disabled")).toBe("true");
    expect(
      within(row).getByRole("button", { name: "Delete other" }).getAttribute("aria-disabled"),
    ).toBe("true");
    expect(newProject().getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button("Cancel"));
    fireEvent.click(edit);
    fireEvent.click(newProject());

    expect(screen.getByRole("region", { name: "Delete doomed?" })).toBeDefined();
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();

    await remove.answer(undefined);

    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "Delete doomed?" })).toBeNull(),
    );
    expect(newProject().getAttribute("aria-disabled")).toBeNull();
    expect(edit.getAttribute("aria-disabled")).toBeNull();
  });

  it("shows a failed save in its own panel, as no other panel could open meanwhile", async () => {
    const patch = held<components["schemas"]["Project"]>();
    renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "first"), project(OTHER_PROJECT_ID, "other")]), {
        "GET /projects/{project_id}": (request) =>
          request.path.endsWith(PROJECT_ID)
            ? project(PROJECT_ID, "first")
            : project(OTHER_PROJECT_ID, "other"),
        "PATCH /projects/{project_id}": patch.reply,
      }),
    );
    const row = await rowOf("first");
    fireEvent.click(within(row).getByRole("button", { name: "Edit first" }));
    type((await screen.findByRole("textbox", { name: "Name" })) as HTMLInputElement, "renamed");
    fireEvent.click(button("Save project"));
    await waiting(button("Save project"));

    expect(button("Cancel").getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(within(await rowOf("other")).getByRole("button", { name: "Edit other" }));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByRole("form", { name: "Edit other" })).toBeNull();

    await patch.answer(broke());

    const form = await screen.findByRole("form", { name: "Edit first" });
    expect(within(form).getByRole("alert").textContent).toContain("Something went wrong");
    expect(nameField().value).toBe("renamed");
  });

  it("keeps the new project's form while it is sent", async () => {
    const post = held<components["schemas"]["Project"]>();
    renderApp(
      PROJECTS,
      routes(() => page([project()]), { "POST /projects": post.reply }),
    );
    const create = await openCreate();
    fireEvent.click(create);
    await waiting(create);

    fireEvent.click(button("Cancel"));
    fireEvent.click(newProject());

    expect(nameField().value).toBe("new one");
  });

  it("deletes once however often it is pressed", async () => {
    const remove = held<undefined>();
    const { api } = renderApp(
      PROJECTS,
      routes(() => page([project(PROJECT_ID, "doomed")]), {
        "DELETE /projects/{project_id}": remove.reply,
      }),
    );
    const doit = await openDelete();

    fireEvent.click(doit);
    await waiting(doit);
    fireEvent.click(doit);

    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo("DELETE /projects/{project_id}")).toHaveLength(1);
  });
});

describe("a change of workspace", () => {
  it("closes the panel and keeps nothing of the old workspace on screen", async () => {
    let answerOther: (value: ProjectPage) => void = () => {};
    const { router } = renderApp(
      PROJECTS,
      routes(
        (request) =>
          request.headers.get("x-workspace-id") === OTHER_WORKSPACE_ID
            ? new Promise<ProjectPage>((resolve) => {
                answerOther = resolve;
              })
            : page([project(PROJECT_ID, "first workspace row")]),
        {
          "GET /workspaces": () => ({
            items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
          }),
        },
      ),
    );
    await screen.findByRole("link", { name: "first workspace row" });
    fireEvent.click(newProject());
    expect(nameField()).toBeDefined();

    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/projects",
        params: { workspaceId: OTHER_WORKSPACE_ID },
      }),
    );

    await screen.findByText("Loading ...");
    expect(screen.queryByRole("link", { name: "first workspace row" })).toBeNull();
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();
    act(() => answerOther(page([project(OTHER_PROJECT_ID, "second workspace row")])));
    expect(await screen.findByRole("link", { name: "second workspace row" })).toBeDefined();
  });
});
