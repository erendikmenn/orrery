import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey, storeApiKey, storedApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { OTHER_WORKSPACE_ID, WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const GENERAL = `/w/${WORKSPACE_ID}/settings/general`;
const KEY = "orr_abcdefghijkl_secret";

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  "GET /workspaces/{workspace_id}": () => workspace(),
  ...extra,
});

const nameField = () => screen.findByLabelText("Workspace name");
const heading = () => screen.findByRole("heading", { name: "Settings", level: 1 });

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  window.sessionStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the settings tabs", () => {
  it("names the six sections and marks the current one", async () => {
    renderApp(GENERAL, routes());
    await heading();

    const nav = screen.getByRole("navigation", { name: "Settings sections" });
    const links = within(nav).getAllByRole("link");
    expect(links.map((link) => link.textContent)).toEqual([
      "General",
      "API keys",
      "Provider credentials",
      "Feedback keys",
      "Model prices",
      "Jobs",
    ]);
    expect(links[0]?.getAttribute("aria-current")).toBe("page");
    expect(links[1]?.getAttribute("aria-current")).toBeNull();
  });

  it("surrounds every section with the tabs", async () => {
    renderApp(
      `/w/${WORKSPACE_ID}/settings/prices`,
      routes({ "GET /model-prices": () => ({ items: [], next_cursor: null }) }),
    );

    await screen.findByRole("heading", { name: "Model prices", level: 1 });
    expect(screen.getByRole("navigation", { name: "Settings sections" })).toBeTruthy();
  });
});

describe("renaming the workspace", () => {
  it("shows the name and saves a new one", async () => {
    const seen: string[] = [];
    const { api } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": (request) => {
          seen.push((request.body as { name: string }).name);
          return workspace(WORKSPACE_ID, "Renamed");
        },
      }),
    );
    const field = await nameField();
    expect((field as HTMLInputElement).value).toBe("Acme Support");

    fireEvent.change(field, { target: { value: "  Renamed  " } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    await screen.findByText("Name saved.");
    expect(seen).toEqual(["Renamed"]);
    const request = api.requestsTo("PATCH /workspaces/{workspace_id}")[0];
    expect(request?.headers.get("content-type")).toBe("application/json");
    expect(request?.headers.has("x-workspace-id")).toBe(false);
  });

  it("reads the list again, so the sidebar shows the new name", async () => {
    const { api } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () => workspace(WORKSPACE_ID, "Renamed"),
      }),
    );
    const field = await nameField();
    const before = api.requestsTo("GET /workspaces").length;

    fireEvent.submit(field.closest("form") as HTMLFormElement);

    await waitFor(() => expect(api.requestsTo("GET /workspaces").length).toBeGreaterThan(before));
  });

  it("marks the field a 400 names, and keeps what was typed", async () => {
    renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () =>
          new ApiFailure(400, "invalid_request", "name is too long", {
            details: { field: "name" },
          }),
      }),
    );
    const field = (await nameField()) as HTMLInputElement;

    fireEvent.change(field, { target: { value: "x".repeat(300) } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("name is too long");
    expect(field.getAttribute("aria-invalid")).toBe("true");
    expect(field.getAttribute("aria-describedby")).toBe(alert.id);
    expect(screen.getByText("req-test")).toBeTruthy();
    expect(field.value).toBe("x".repeat(300));
  });

  it("shows a conflict where the action was, keeps the input and refreshes the workspace", async () => {
    const { api } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () =>
          new ApiFailure(409, "conflict", "a workspace of the organization has this name"),
      }),
    );
    const field = (await nameField()) as HTMLInputElement;
    const before = api.requestsTo("GET /workspaces/{workspace_id}").length;

    fireEvent.change(field, { target: { value: "Taken" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("a workspace of the organization has this name");
    expect(alert.textContent).toContain("req-test");
    expect(field.value).toBe("Taken");
    await waitFor(() =>
      expect(api.requestsTo("GET /workspaces/{workspace_id}").length).toBeGreaterThan(before),
    );
  });

  it("never retries a failed save on its own, and offers Try again", async () => {
    let answers = 0;
    const { api } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () => {
          answers += 1;
          return answers === 1
            ? new ApiFailure(500, "internal", "storage failed")
            : workspace(WORKSPACE_ID, "Renamed");
        },
      }),
    );
    const field = await nameField();

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    const retry = await screen.findByRole("button", { name: "Try again" });
    expect(api.requestsTo("PATCH /workspaces/{workspace_id}")).toHaveLength(1);
    retry.focus();

    fireEvent.click(retry);

    // Try again goes away once pressed, and hands focus to the button that stays.
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /^Sav/ }));
    await screen.findByText("Name saved.");
    expect(api.requestsTo("PATCH /workspaces/{workspace_id}")).toHaveLength(2);
  });

  it("sends one request when saved twice", async () => {
    let release: () => void = () => {};
    const { api } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () =>
          new Promise<ReturnType<typeof workspace>>((resolve) => {
            release = () => resolve(workspace(WORKSPACE_ID, "Renamed"));
          }),
      }),
    );
    const field = await nameField();

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByRole("button", { name: "Saving ..." });
    fireEvent.submit(field.closest("form") as HTMLFormElement);
    release();

    await screen.findByText("Name saved.");
    expect(api.requestsTo("PATCH /workspaces/{workspace_id}")).toHaveLength(1);
  });

  it("keeps the saved workspace in the cache, so the name does not come back", async () => {
    const { queryClient } = renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () => workspace(WORKSPACE_ID, "Renamed"),
      }),
    );
    const field = await nameField();

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByText("Name saved.");

    expect(queryClient.getQueryData([WORKSPACE_ID, "workspace"])).toMatchObject({
      name: "Renamed",
    });
  });

  it("drops Name saved when the name changes, and on a later failure", async () => {
    let answers = 0;
    renderApp(
      GENERAL,
      routes({
        "PATCH /workspaces/{workspace_id}": () => {
          answers += 1;
          return answers < 3
            ? workspace(WORKSPACE_ID, "Renamed")
            : new ApiFailure(500, "internal", "storage failed");
        },
      }),
    );
    const field = await nameField();

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByText("Name saved.");
    fireEvent.change(field, { target: { value: "Again" } });
    expect(screen.queryByText("Name saved.")).toBeNull();

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByText("Name saved.");
    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByRole("alert");
    expect(screen.queryByText("Name saved.")).toBeNull();
  });

  it("shows the workspace of the URL, also when it is already cached", async () => {
    const { router } = renderApp(
      GENERAL,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
        "GET /workspaces/{workspace_id}": (request) =>
          request.path.endsWith(OTHER_WORKSPACE_ID)
            ? workspace(OTHER_WORKSPACE_ID, "Other")
            : workspace(),
      }),
    );
    const at = (workspaceId: string) =>
      act(async () => {
        await router.navigate({ to: "/w/$workspaceId/settings/general", params: { workspaceId } });
      });
    await nameField();

    await at(OTHER_WORKSPACE_ID);
    await waitFor(async () =>
      expect(((await nameField()) as HTMLInputElement).value).toBe("Other"),
    );
    await at(WORKSPACE_ID);

    await waitFor(async () =>
      expect(((await nameField()) as HTMLInputElement).value).toBe("Acme Support"),
    );
  });

  it("keeps a typed name when the workspace is read again", async () => {
    const { router, queryClient } = renderApp(GENERAL, routes());
    const field = (await nameField()) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "Half typed" } });

    await act(async () => {
      await queryClient.invalidateQueries();
    });
    await router.invalidate();

    expect(field.value).toBe("Half typed");
  });
});

describe("the five states of General", () => {
  it("loading: the frame stays and the section says so", async () => {
    let release: (value: ReturnType<typeof workspace>) => void = () => {};
    renderApp(
      GENERAL,
      routes({
        "GET /workspaces/{workspace_id}": () =>
          new Promise<ReturnType<typeof workspace>>((resolve) => {
            release = resolve;
          }),
      }),
    );

    await heading();
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.getByRole("group", { name: "Theme" })).toBeTruthy();

    await act(async () => {
      release(workspace());
      await Promise.resolve();
    });
    await nameField();
  });

  it("empty: a workspace that is not listed is said to be missing, with a way back", async () => {
    renderApp(
      `/w/${OTHER_WORKSPACE_ID}/settings/general`,
      routes({ "GET /workspaces": () => ({ items: [workspace()] }) }),
    );

    await screen.findByText("There is no such workspace here");
    expect(screen.getByRole("link", { name: "Go to your workspace" })).toBeTruthy();
  });

  it("error: shows the failure in place of the name, and the rest of the page works", async () => {
    let answers = 0;
    renderApp(
      GENERAL,
      routes({
        "GET /workspaces/{workspace_id}": () => {
          answers += 1;
          return answers === 1 ? new ApiFailure(500, "internal", "storage failed") : workspace();
        },
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("storage failed");
    expect(alert.textContent).toContain("req-test");
    expect(screen.queryByLabelText("Workspace name")).toBeNull();
    expect(screen.getByRole("group", { name: "Theme" })).toBeTruthy();

    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    await nameField();
  });

  it("error: data on screen stays when a later read fails, with a line that says so", async () => {
    let answers = 0;
    const { queryClient } = renderApp(
      GENERAL,
      routes({
        "GET /workspaces/{workspace_id}": () => {
          answers += 1;
          return answers === 1 ? workspace() : new ApiFailure(500, "internal", "storage failed");
        },
      }),
    );
    const field = (await nameField()) as HTMLInputElement;

    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: [WORKSPACE_ID, "workspace"] });
    });

    await screen.findByText("What is shown may be out of date.");
    expect(field.value).toBe("Acme Support");
    expect(screen.getByRole("textbox", { name: "Workspace name" })).toBe(field);
  });

  it("error: a failed read of the workspace list leaves the page, its result and a stale line", async () => {
    let lists = 0;
    renderApp(
      GENERAL,
      routes({
        "GET /workspaces": () => {
          lists += 1;
          return lists === 1
            ? { items: [workspace()] }
            : new ApiFailure(500, "internal", "storage failed");
        },
        "PATCH /workspaces/{workspace_id}": () => workspace(WORKSPACE_ID, "Renamed"),
      }),
    );
    const field = (await nameField()) as HTMLInputElement;

    fireEvent.change(field, { target: { value: "Renamed" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    await screen.findByText("Name saved.");
    await screen.findByText("What is shown may be out of date.");
    expect(screen.getByRole("textbox", { name: "Workspace name" })).toBe(field);
    expect(screen.getByRole("navigation", { name: "Settings sections" })).toBeTruthy();
    expect(screen.getByRole("table", { name: "Workspaces" })).toBeTruthy();
  });

  it("running spans: nothing polls this page", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const { api } = renderApp(GENERAL, routes());
    await nameField();
    const before = api.requests.length;

    await act(() => vi.advanceTimersByTimeAsync(60_000));

    expect(api.requests).toHaveLength(before);
  });

  it("large data: a long list of workspaces keeps only the rows in view", async () => {
    const many = Array.from({ length: 2000 }, (_, index) =>
      workspace(`00000000-0000-4000-8000-${String(index).padStart(12, "0")}`, `w${index}`),
    );
    renderApp(GENERAL, routes({ "GET /workspaces": () => ({ items: [workspace(), ...many] }) }));

    const table = await screen.findByRole("table", { name: "Workspaces" });

    expect(within(table).getAllByRole("row").length).toBeLessThan(40);
    expect(table.getAttribute("aria-rowcount")).toBe("2002");
  });
});

describe("the list of workspaces", () => {
  it("is wide enough for its grid", async () => {
    renderApp(GENERAL, routes());

    const table = await screen.findByRole("table", { name: "Workspaces" });

    const floor = gridFloor(table.style.getPropertyValue("--table-grid"));
    expect(Number.parseInt(table.style.minWidth, 10)).toBeGreaterThanOrEqual(floor);
  });

  it("links each workspace and marks the current one with a word", async () => {
    renderApp(
      GENERAL,
      routes({
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
      }),
    );

    const table = await screen.findByRole("table", { name: "Workspaces" });
    const current = within(table).getByRole("link", { name: /Acme Support/ });
    expect(current.textContent).toContain("current");
    expect(current.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}`);
    const other = within(table).getByRole("link", { name: "Other" });
    expect(other.getAttribute("href")).toBe(`/w/${OTHER_WORKSPACE_ID}`);
  });
});

describe("creating a workspace", () => {
  it("is hidden when a key is in use", async () => {
    storeApiKey(KEY);
    renderApp(GENERAL, routes());
    await nameField();

    expect(screen.queryByLabelText("New workspace name")).toBeNull();
  });

  it("is offered in local mode, posts the name and lists the new workspace", async () => {
    const items = [workspace()];
    const { api } = renderApp(
      GENERAL,
      routes({
        "GET /workspaces": () => ({ items }),
        "POST /workspaces": (request) => {
          const created = workspace(OTHER_WORKSPACE_ID, (request.body as { name: string }).name);
          items.push(created);
          return created;
        },
      }),
    );
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;

    fireEvent.change(field, { target: { value: " Second " } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    await screen.findByText("Workspace Second created.");
    expect(api.requestsTo("POST /workspaces")[0]?.body).toEqual({ name: "Second" });
    expect(field.value).toBe("");
    const table = await screen.findByRole("table", { name: "Workspaces" });
    await within(table).findByRole("link", { name: "Second" });
  });

  it("hands focus to Create workspace when Try again goes away", async () => {
    renderApp(
      GENERAL,
      routes({ "POST /workspaces": () => new ApiFailure(500, "internal", "storage failed") }),
    );
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "Second" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();

    fireEvent.click(retry);

    expect(document.activeElement).toBe(screen.getByRole("button", { name: /^Creat/ }));
  });

  it("breaks a long created name, so it cannot widen the page at 360 px", async () => {
    const name = "n".repeat(200);
    renderApp(GENERAL, routes({ "POST /workspaces": () => workspace(OTHER_WORKSPACE_ID, name) }));
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;

    fireEvent.change(field, { target: { value: name } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    const created = await screen.findByText(`Workspace ${name} created.`);
    expect(created.className).toContain("wrap-anywhere");
  });

  it("sends one request when created twice", async () => {
    let release: () => void = () => {};
    const { api } = renderApp(
      GENERAL,
      routes({
        "POST /workspaces": () =>
          new Promise<ReturnType<typeof workspace>>((resolve) => {
            release = () => resolve(workspace(OTHER_WORKSPACE_ID, "Second"));
          }),
      }),
    );
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "Second" } });

    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByRole("button", { name: "Creating ..." });
    fireEvent.submit(field.closest("form") as HTMLFormElement);
    release();

    await screen.findByText("Workspace Second created.");
    expect(api.requestsTo("POST /workspaces")).toHaveLength(1);
  });

  it("reads the list again on a conflict and drops an earlier created line", async () => {
    let answers = 0;
    const { api } = renderApp(
      GENERAL,
      routes({
        "POST /workspaces": () => {
          answers += 1;
          return answers === 1
            ? workspace(OTHER_WORKSPACE_ID, "First")
            : new ApiFailure(409, "conflict", "a workspace of the organization has this name");
        },
      }),
    );
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "First" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);
    await screen.findByText("Workspace First created.");
    const before = api.requestsTo("GET /workspaces").length;

    fireEvent.change(field, { target: { value: "Taken" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    await screen.findByRole("alert");
    expect(screen.queryByText("Workspace First created.")).toBeNull();
    await waitFor(() => expect(api.requestsTo("GET /workspaces").length).toBeGreaterThan(before));
  });

  it("shows a conflict and keeps what was typed", async () => {
    renderApp(
      GENERAL,
      routes({
        "POST /workspaces": () =>
          new ApiFailure(409, "conflict", "a workspace of the organization has this name"),
      }),
    );
    const field = (await screen.findByLabelText("New workspace name")) as HTMLInputElement;

    fireEvent.change(field, { target: { value: "Taken" } });
    fireEvent.submit(field.closest("form") as HTMLFormElement);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("a workspace of the organization has this name");
    expect(field.value).toBe("Taken");
  });
});

describe("the session on General", () => {
  it("has the theme choice in local mode, and no Sign out", async () => {
    renderApp(GENERAL, routes());
    await nameField();

    expect(screen.getByRole("button", { name: "Night" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
  });

  it("offers Sign out when a key is in use, which forgets the key", async () => {
    storeApiKey(KEY);
    const { router, api } = renderApp(
      GENERAL,
      routes({
        // As with --auth api-key: once the key is gone, the list is refused.
        "GET /workspaces": (request) =>
          request.headers.has("x-api-key")
            ? { items: [workspace()] }
            : new ApiFailure(401, "unauthorized", "an API key is required"),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));

    await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
    expect(storedApiKey()).toBeNull();
    expect(api.requests.some((request) => request.headers.get("x-api-key") === KEY)).toBe(true);
    expect(router.state.location.search).toEqual({});
  });

  it("forgets what was read with the key when signing out", async () => {
    storeApiKey(KEY);
    const { queryClient } = renderApp(
      GENERAL,
      routes({
        "GET /workspaces": (request) =>
          request.headers.has("x-api-key")
            ? { items: [workspace()] }
            : new ApiFailure(401, "unauthorized", "an API key is required"),
      }),
    );
    await nameField();
    expect(queryClient.getQueryData([WORKSPACE_ID, "workspace"])).toBeDefined();

    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));

    await waitFor(() =>
      expect(queryClient.getQueryData([WORKSPACE_ID, "workspace"])).toBeUndefined(),
    );
    expect(queryClient.getQueryData(["workspaces"])).toBeUndefined();
  });
});
