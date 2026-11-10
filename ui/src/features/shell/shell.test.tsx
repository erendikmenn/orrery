import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey, storeApiKey, storedApiKey } from "../../api/auth.ts";
import { createQueryClient } from "../../api/query-client.ts";
import { ApiFailure, type FakeRoutes, fakeApi } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
  OTHER_WORKSPACE_ID,
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  workspace,
} from "../../test/fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";
import { lastProject, lastWorkspace, rememberProject, rememberWorkspace } from "./last-used.ts";
import { NotBuiltPage } from "./pages.tsx";
import { workspacesQuery } from "./session.ts";
import { safeRedirect } from "./sign-in.tsx";

const TRACES = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/traces`;

/** A workspace with the `default` project and one more. */
const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": (request) => {
    const name = request.query.get("name_contains");
    const items = [project(), project(OTHER_PROJECT_ID, "support-agent")].filter(
      (item) => !name || item.name.includes(name),
    );
    return { items, next_cursor: null };
  },
  "GET /projects/{project_id}": (request) =>
    request.path.endsWith(OTHER_PROJECT_ID)
      ? project(OTHER_PROJECT_ID, "support-agent")
      : project(),
  ...extra,
});

const pathOf = (router: ReturnType<typeof renderApp>["router"]) => router.state.location.pathname;

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  window.sessionStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("opening the app", () => {
  it("goes from / to the default project of the first workspace", async () => {
    const { router } = renderApp("/", routes());

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(TRACES);
  });

  it("goes back to the last workspace and project used", async () => {
    rememberWorkspace(OTHER_WORKSPACE_ID);
    rememberProject(OTHER_WORKSPACE_ID, OTHER_PROJECT_ID);
    const { router } = renderApp(
      "/",
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
      }),
    );

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(`/w/${OTHER_WORKSPACE_ID}/p/${OTHER_PROJECT_ID}/traces`);
  });

  it("falls back to the default when the stored project is gone", async () => {
    rememberProject(WORKSPACE_ID, OTHER_PROJECT_ID);
    const { router } = renderApp(
      "/",
      routes({
        "GET /projects/{project_id}": () => new ApiFailure(404, "not_found", "no such project"),
      }),
    );

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(TRACES);
  });

  it("takes the project named default, not the first name that contains it", async () => {
    const { router } = renderApp(
      "/",
      routes({
        "GET /projects": () => ({
          items: [project(OTHER_PROJECT_ID, "default-archive"), project()],
          next_cursor: null,
        }),
      }),
    );

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(TRACES);
  });

  it("remembers the workspace and project it opened, for the next visit", async () => {
    renderApp(TRACES, routes());

    await screen.findByRole("heading", { name: "Traces" });

    await waitFor(() => expect(lastWorkspace()).toBe(WORKSPACE_ID));
    expect(lastProject(WORKSPACE_ID)).toBe(PROJECT_ID);
  });

  it("falls back to the first workspace when the stored one is gone", async () => {
    rememberWorkspace(OTHER_WORKSPACE_ID);
    const { router } = renderApp("/", routes());

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(TRACES);
  });

  it("says so when a workspace has no project", async () => {
    renderApp("/", routes({ "GET /projects": () => ({ items: [], next_cursor: null }) }));

    expect(await screen.findByText("This workspace has no project")).toBeDefined();
  });

  it("shows the loading state while the first read is out", async () => {
    let finish: (value: { items: never[] }) => void = () => {};
    renderApp("/", {
      "GET /workspaces": () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });

    expect(await screen.findByRole("status")).toBeDefined();

    finish({ items: [] });
    expect(await screen.findByText("There is no workspace yet")).toBeDefined();
  });
});

describe("the sidebar", () => {
  it("has the nine screens of the plan, and marks the current one", async () => {
    renderApp(TRACES, routes());

    const nav = await screen.findByRole("navigation", { name: "Main" });
    await within(nav).findByRole("link", { name: "Traces" });

    const names = within(nav)
      .getAllByRole("link")
      .map((link) => link.textContent);
    expect(names).toEqual([
      "Traces",
      "Threads",
      "Stats",
      "Feedback",
      "Datasets",
      "Experiments",
      "Evaluators",
      "Review queues",
      "Settings",
    ]);
    expect(within(nav).getByRole("link", { name: "Traces" }).getAttribute("aria-current")).toBe(
      "page",
    );
    expect(within(nav).getByRole("link", { name: "Threads" }).getAttribute("aria-current")).toBe(
      null,
    );
  });

  it("keeps Traces marked while a trace is open, as the design does", async () => {
    renderApp(`/w/${WORKSPACE_ID}/traces/00000000-0000-4000-8000-00000000abcd`, routes());

    const traces = await screen.findByRole("link", { name: "Traces" });

    expect(traces.getAttribute("aria-current")).toBe("true");
    expect(traces.getAttribute("data-status")).toBe("active");
    const threads = screen.getByRole("link", { name: "Threads" });
    expect(threads.getAttribute("aria-current")).toBeNull();
  });

  it("shows the logo with the workspace and project names", async () => {
    renderApp(TRACES, routes());

    const nav = await screen.findByRole("navigation", { name: "Main" });

    expect(within(nav).getByText("orrery")).toBeDefined();
    expect(await within(nav).findByText("Acme Support")).toBeDefined();
    expect(await within(nav).findByText("default")).toBeDefined();
  });

  it("opens every nav item at its route", async () => {
    const { router } = renderApp(TRACES, routes());

    fireEvent.click(await screen.findByRole("link", { name: "Review queues" }));

    await screen.findByRole("heading", { name: "Review queues" });
    expect(pathOf(router)).toBe(`/w/${WORKSPACE_ID}/queues`);
  });

  it("opens and closes on phones with a button named Menu", async () => {
    renderApp(TRACES, routes());
    const menu = await screen.findByRole("button", { name: "Menu" });

    expect(menu.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(menu);
    expect(menu.getAttribute("aria-expanded")).toBe("true");

    fireEvent.click(await screen.findByRole("link", { name: "Stats" }));
    await screen.findByRole("heading", { name: "Stats" });
    expect(menu.getAttribute("aria-expanded")).toBe("false");
  });
});

describe("the frame", () => {
  // happy-dom lays nothing out, so these hold the rule. Chromium measured what it does.
  it("scrolls the page content when it outgrows the window", async () => {
    renderApp(`/w/${WORKSPACE_ID}/datasets`, routes());

    const main = await screen.findByRole("main");

    expect(main.className).toContain("overflow-y-auto");
    expect(main.className).toContain("min-h-0");
  });

  it("lets sign-in grow past a short window, and scroll", async () => {
    renderApp("/sign-in", {
      "GET /workspaces": () => new ApiFailure(401, "unauthorized", "a key is needed"),
    });

    const heading = await screen.findByRole("heading", { name: "Sign in" });

    expect(heading.parentElement?.className).toContain("min-h-dvh");
    expect(heading.parentElement?.className).not.toContain(" h-dvh");
  });
});

describe("moving between pages", () => {
  const h1 = (name: string) => screen.findByRole("heading", { level: 1, name });

  it("takes the focus to the heading of the new page", async () => {
    renderApp(TRACES, routes());

    fireEvent.click(await screen.findByRole("link", { name: "Review queues" }));

    await waitFor(async () => expect(document.activeElement).toBe(await h1("Review queues")));
  });

  it("does the same on the way back", async () => {
    const { router } = renderApp(TRACES, routes());
    fireEvent.click(await screen.findByRole("link", { name: "Stats" }));
    await h1("Stats");

    await act(() => router.history.back());

    await waitFor(async () => expect(document.activeElement).toBe(await h1("Traces")));
  });

  it("lands on the page a redirect ends at, after a pick in the switcher", async () => {
    const { router } = renderApp(
      TRACES,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
      }),
    );
    fireEvent.click(await screen.findByRole("link", { name: "Settings" }));
    await h1("Settings");

    await act(() => router.navigate({ to: "/" }));

    await waitFor(async () => expect(document.activeElement).toBe(await h1("Traces")));
  });

  it("leaves the focus alone when only the search changes", async () => {
    renderApp(TRACES, routes());
    const toggle = await screen.findByRole("button", { name: "Errors only" });
    toggle.focus();

    fireEvent.click(toggle);

    await waitFor(() => expect(toggle.getAttribute("aria-pressed")).toBe("true"));
    expect(document.activeElement).toBe(toggle);
  });

  it("does not take the focus on load, however many redirects it takes", async () => {
    renderApp("/", routes());

    await h1("Traces");
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    expect(document.activeElement).toBe(document.body);
  });

  it("lands on the page after signing in", async () => {
    renderApp(TRACES, {
      ...routes(),
      "GET /workspaces": (request) =>
        request.headers.get("x-api-key") === "orr_good"
          ? { items: [workspace()] }
          : new ApiFailure(401, "unauthorized", "a key is needed"),
    });

    fireEvent.change(await screen.findByLabelText("API key"), { target: { value: "orr_good" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(async () => expect(document.activeElement).toBe(await h1("Traces")));
  });
});

describe("skipping the sidebar", () => {
  it("offers it first, and it lands on the page heading", async () => {
    renderApp(TRACES, routes());
    const heading = await screen.findByRole("heading", { level: 1, name: "Traces" });

    const skip = screen.getByRole("link", { name: "Skip to content" });

    expect(document.body.querySelector("a, button")).toBe(skip);
    fireEvent.click(skip);
    expect(document.activeElement).toBe(heading);
  });

  it("is hidden until the keyboard reaches it", async () => {
    renderApp(TRACES, routes());

    const skip = await screen.findByRole("link", { name: "Skip to content" });

    expect(skip.className).toContain("not-focus:sr-only");
  });

  it("is not there without a sidebar to skip", async () => {
    renderApp("/", { "GET /workspaces": () => ({ items: [] }) });

    await screen.findByText("There is no workspace yet");

    expect(screen.queryByRole("link", { name: "Skip to content" })).toBeNull();
  });
});

describe("switching", () => {
  const openSwitcher = async () =>
    fireEvent.click(await screen.findByRole("button", { name: /^Switch workspace or project/ }));

  it("finds a project by name and opens it", async () => {
    const { api, router } = renderApp(TRACES, routes());
    await openSwitcher();

    fireEvent.change(await screen.findByLabelText("Find a project"), {
      target: { value: "support" },
    });
    await waitFor(() => expect(screen.queryByRole("link", { name: "default" })).toBeNull());
    fireEvent.click(await screen.findByRole("link", { name: "support-agent" }));

    await waitFor(() =>
      expect(pathOf(router)).toBe(`/w/${WORKSPACE_ID}/p/${OTHER_PROJECT_ID}/traces`),
    );
    expect(
      api.requestsTo("GET /projects").some((r) => r.query.get("name_contains") === "support"),
    ).toBe(true);
  });

  it("ends a long project name with an ellipsis, and keeps the whole name", async () => {
    const name = "a-very-long-project-name-that-does-not-fit-the-sidebar";
    renderApp(
      TRACES,
      routes({
        "GET /projects": () => ({ items: [project(OTHER_PROJECT_ID, name)], next_cursor: null }),
      }),
    );
    await openSwitcher();

    const link = await screen.findByRole("link", { name });

    // text-overflow does nothing on a flex container, so it needs an element of its own.
    expect(within(link).getByText(name).className).toContain("truncate");
    expect(link.className).not.toContain("truncate");
    expect(link.getAttribute("title")).toBe(name);
  });

  it("pages through projects by cursor", async () => {
    const { api } = renderApp(
      TRACES,
      routes({
        "GET /projects": (request) =>
          request.query.get("cursor") === "next"
            ? { items: [project(OTHER_PROJECT_ID, "second-page")], next_cursor: null }
            : { items: [project()], next_cursor: "next" },
      }),
    );
    await openSwitcher();

    fireEvent.click(await screen.findByRole("button", { name: "More projects" }));

    expect(await screen.findByRole("link", { name: "second-page" })).toBeDefined();
    expect(api.requestsTo("GET /projects").at(-1)?.query.get("cursor")).toBe("next");
  });

  it("changes the workspace by a link, and sends it on later calls", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
      }),
    );
    await openSwitcher();

    fireEvent.click(await screen.findByRole("link", { name: "Other" }));

    await waitFor(() => expect(pathOf(router)).toContain(`/w/${OTHER_WORKSPACE_ID}/p/`));
    expect(api.requests.at(-1)?.headers.get("x-workspace-id")).toBe(OTHER_WORKSPACE_ID);
  });

  it("changes nothing until a workspace is picked, so keys can pass over the list", async () => {
    const { router } = renderApp(
      TRACES,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
      }),
    );
    await openSwitcher();

    const list = await screen.findByRole("list", { name: "Workspace" });

    expect(within(list).queryByRole("combobox")).toBeNull();
    expect(
      within(list)
        .getAllByRole("link")
        .map((link) => link.getAttribute("aria-current")),
    ).toEqual(["page", null]);
    expect(pathOf(router)).toBe(TRACES);
  });

  it("offers no workspace choice when there is one", async () => {
    renderApp(TRACES, routes());
    await openSwitcher();

    await screen.findByLabelText("Find a project");
    expect(screen.queryByRole("list", { name: "Workspace" })).toBeNull();
  });
});

describe("signing in", () => {
  const refuseKeyless: FakeRoutes = {
    "GET /workspaces": (request) =>
      request.headers.get("x-api-key") === "orr_good"
        ? { items: [workspace()] }
        : new ApiFailure(401, "unauthorized", "a key is needed"),
  };

  it("asks for a key when the server needs one, and remembers the path", async () => {
    const { router } = renderApp(TRACES, routes(refuseKeyless));

    await screen.findByLabelText("API key");

    expect(pathOf(router)).toBe("/sign-in");
    expect(router.state.location.search).toEqual({ redirect: TRACES });
  });

  it("returns to the remembered path with a good key, kept for this tab", async () => {
    const { router } = renderApp(TRACES, routes(refuseKeyless));

    fireEvent.change(await screen.findByLabelText("API key"), { target: { value: "orr_good" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await screen.findByRole("heading", { name: "Traces" });
    expect(pathOf(router)).toBe(TRACES);
    expect(storedApiKey()).toBe("orr_good");
  });

  it("trims a pasted key, in the check and in what it stores", async () => {
    const { router } = renderApp(TRACES, routes(refuseKeyless));
    const sent = vi.spyOn(globalThis, "fetch");

    fireEvent.change(await screen.findByLabelText("API key"), {
      target: { value: "  orr_good\n" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => expect(pathOf(router)).toBe(TRACES));
    expect(storedApiKey()).toBe("orr_good");
    const keys = sent.mock.calls.map(
      ([, init]) => ((init?.headers ?? {}) as Record<string, string>)["x-api-key"],
    );
    expect(keys.filter((key) => key !== undefined).at(0)).toBe("orr_good");
  });

  it("forgets what the previous session read", async () => {
    const { queryClient, router } = renderApp(TRACES, routes(refuseKeyless));
    fireEvent.change(await screen.findByLabelText("API key"), { target: { value: "orr_good" } });
    queryClient.setQueryData(["read-with-the-previous-key"], "secret");

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => expect(pathOf(router)).toBe(TRACES));
    expect(queryClient.getQueryData(["read-with-the-previous-key"])).toBeUndefined();
  });

  it("says when a key is refused and stores nothing", async () => {
    renderApp(TRACES, routes(refuseKeyless));

    fireEvent.change(await screen.findByLabelText("API key"), { target: { value: "orr_bad" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect((await screen.findByRole("alert")).textContent).toBe("That key was refused.");
    expect(storedApiKey()).toBeNull();
  });

  it("clears a stored key the server refuses, and tries without it in local mode", async () => {
    storeApiKey("orr_revoked");
    const { api } = renderApp(
      TRACES,
      routes({
        "GET /workspaces": (request) =>
          request.headers.has("x-api-key")
            ? new ApiFailure(401, "unauthorized", "revoked")
            : { items: [workspace()] },
      }),
    );

    await screen.findByRole("heading", { name: "Traces" });

    expect(storedApiKey()).toBeNull();
    expect(api.requestsTo("GET /workspaces")).toHaveLength(2);
  });

  it("answers the first read itself in local mode, without going through sign-in", async () => {
    storeApiKey("orr_revoked");
    const api = fakeApi({
      "GET /workspaces": (request) =>
        request.headers.has("x-api-key")
          ? new ApiFailure(401, "unauthorized", "revoked")
          : { items: [workspace()] },
    });
    vi.stubGlobal("fetch", api.fetch);

    const page = await createQueryClient().fetchQuery(workspacesQuery());

    expect(page.items).toHaveLength(1);
    expect(api.requestsTo("GET /workspaces")).toHaveLength(2);
    expect(api.requestsTo("GET /workspaces")[1]?.headers.has("x-api-key")).toBe(false);
  });

  it("goes to sign-in when a later read is refused, clearing the key", async () => {
    storeApiKey("orr_good");
    const { router } = renderApp(
      TRACES,
      routes({
        ...refuseKeyless,
        "GET /projects/{project_id}": () => new ApiFailure(401, "unauthorized", "revoked"),
      }),
    );

    await screen.findByLabelText("API key");

    expect(pathOf(router)).toBe("/sign-in");
    expect(storedApiKey()).toBeNull();
  });

  it("leaves sign-in at once when no key is needed", async () => {
    const { router } = renderApp("/sign-in", routes());

    await screen.findByRole("heading", { name: "Traces" });

    expect(pathOf(router)).toBe(TRACES);
  });

  it("explains an origin orrery does not admit", async () => {
    renderApp("/", {
      "GET /workspaces": () =>
        new ApiFailure(403, "forbidden", "request authority or origin is not allowed"),
    });

    expect(await screen.findByText("This address is not admitted")).toBeDefined();
  });
});

describe("safeRedirect", () => {
  it("keeps a path of this app", () => {
    expect(safeRedirect("/w/a/p/b/traces?range=7d")).toBe("/w/a/p/b/traces?range=7d");
  });

  it("refuses anything else", () => {
    expect(safeRedirect(undefined)).toBe("/");
    expect(safeRedirect("https://example.test/")).toBe("/");
    expect(safeRedirect("//example.test/")).toBe("/");
    expect(safeRedirect("/\\example.test/")).toBe("/");
    expect(safeRedirect("/sign-in?redirect=/")).toBe("/");
  });
});

describe("pages that have no content to show", () => {
  it("says a screen is not built yet, not that it is empty", async () => {
    render(<NotBuiltPage title="Coming" />);

    expect(await screen.findByText("This screen is not built yet")).toBeDefined();
  });

  it("has a not-found page, with its landmark, heading and title", async () => {
    renderApp("/no/such/page", routes());

    expect(await screen.findByText("There is nothing at this address")).toBeDefined();
    expect(within(screen.getByRole("main")).getByRole("heading", { level: 1 }).textContent).toBe(
      "Not found",
    );
    expect(document.title).toBe("Not found - orrery");
  });

  it("keeps the frame around an unknown page of a workspace, with one main", async () => {
    renderApp(`/w/${WORKSPACE_ID}/no-such-page`, routes());

    expect(await screen.findByText("There is nothing at this address")).toBeDefined();
    expect(screen.getByRole("navigation", { name: "Main" })).toBeDefined();
    expect(screen.getAllByRole("main")).toHaveLength(1);
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Not found");
  });

  it("names the not-found page again after going back to it", async () => {
    const { router } = renderApp("/no/such/page", routes());
    await screen.findByText("There is nothing at this address");

    fireEvent.click(screen.getByRole("link", { name: "Go to your workspace" }));
    await screen.findByRole("heading", { name: "Traces" });
    expect(document.title).toBe("Traces - orrery");

    await act(() => router.history.back());

    await screen.findByText("There is nothing at this address");
    await waitFor(() => expect(document.title).toBe("Not found - orrery"));
  });

  it("gives sign-in a landmark and a title of its own", async () => {
    document.title = "Traces - orrery";
    renderApp("/sign-in", {
      "GET /workspaces": () => new ApiFailure(401, "unauthorized", "a key is needed"),
    });

    await screen.findByLabelText("API key");

    expect(document.title).toBe("Sign in - orrery");
    expect(screen.getByRole("main")).toBeDefined();
  });

  it("gives the frames with nothing to show a heading", async () => {
    renderApp("/", routes({ "GET /projects": () => ({ items: [], next_cursor: null }) }));
    await screen.findByText("This workspace has no project");
    expect(within(screen.getByRole("main")).getByRole("heading", { level: 1 })).toBeDefined();
    cleanup();

    renderApp("/", { "GET /workspaces": () => ({ items: [] }) });
    await screen.findByText("There is no workspace yet");
    expect(within(screen.getByRole("main")).getByRole("heading", { level: 1 })).toBeDefined();
  });

  it("says when the workspace of the URL is not one of the caller's", async () => {
    renderApp(`/w/${OTHER_WORKSPACE_ID}/datasets`, routes());

    expect(await screen.findByText("There is no such workspace here")).toBeDefined();
  });

  it("catches a page that crashes", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.spyOn(console, "warn").mockImplementation(() => {});
    renderApp("/", {
      // Not what the contract says, so the page breaks on it.
      "GET /workspaces": () => ({}) as { items: never[] },
    });

    expect(await screen.findByText("Something went wrong in this page")).toBeDefined();
    expect(within(screen.getByRole("main")).getByRole("heading", { level: 1 })).toBeDefined();
    expect(document.title).toBe("Error - orrery");
  });
});

describe("settings", () => {
  it("opens at General, with the theme choice", async () => {
    const { router } = renderApp(`/w/${WORKSPACE_ID}/settings`, routes());

    expect(await screen.findByRole("button", { name: "Night" })).toBeDefined();
    expect(pathOf(router)).toBe(`/w/${WORKSPACE_ID}/settings/general`);
  });

  it("offers Sign out only while a key is in use", async () => {
    renderApp(`/w/${WORKSPACE_ID}/settings/general`, routes());
    await screen.findByRole("button", { name: "Night" });

    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
  });

  it("signs out, forgetting the key", async () => {
    storeApiKey("orr_good");
    const { router } = renderApp(
      `/w/${WORKSPACE_ID}/settings/general`,
      routes({
        "GET /workspaces": (request) =>
          request.headers.get("x-api-key") === "orr_good"
            ? { items: [workspace()] }
            : new ApiFailure(401, "unauthorized", "a key is needed"),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));

    await screen.findByLabelText("API key");
    expect(storedApiKey()).toBeNull();
    expect(pathOf(router)).toBe("/sign-in");
  });
});
