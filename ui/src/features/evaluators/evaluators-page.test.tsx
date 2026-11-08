import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { EVALUATOR_ID, credential, judge } from "../../test/evaluator-fixtures.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/evaluators`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /provider-credentials": () => ({ items: [credential()] }),
    ...extra,
  }) satisfies FakeRoutes;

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

describe("the evaluators list", () => {
  it("shows name, kind, keys and revision, and links to the evaluator", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators": () => ({
          items: [judge({ feedback_keys: ["correct", "style"] })],
          next_cursor: null,
        }),
      }),
    );

    const row = await screen.findByRole("row", { name: /correctness/ });
    expect(within(row).getByText("llm_judge")).toBeTruthy();
    expect(within(row).getByText("correct, style")).toBeTruthy();
    expect(within(row).getByText("3")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "correctness" }).getAttribute("href")).toBe(
      `${PAGE}/${EVALUATOR_ID}`,
    );
  });

  it("shows an open kind as it came, and does not break on it", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators": () => ({
          items: [{ ...judge(), kind: "decision" as never }],
          next_cursor: null,
        }),
      }),
    );
    expect(await screen.findByText("decision")).toBeTruthy();
  });

  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "GET /evaluators": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("offers to create the first evaluator when there are none", async () => {
    renderApp(PAGE, routes({ "GET /evaluators": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText("No evaluators yet")).toBeTruthy();
    expect(
      screen
        .getAllByRole("link", { name: "New evaluator" })
        .map((link) => link.getAttribute("href")),
    ).toContain(`${PAGE}/new`);
    await waitFor(() => expect(screen.queryByText(/needs a provider credential/)).toBeNull());
  });

  it("says an LLM judge needs a credential first, and links to settings", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators": () => ({ items: [], next_cursor: null }),
        "GET /provider-credentials": () => ({ items: [] }),
      }),
    );
    expect(await screen.findByText(/needs a provider credential first/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Add one in Settings" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/settings/credentials`,
    );
  });

  it("shows an error with its request id, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /evaluators": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [judge()], next_cursor: null },
      }),
    );

    expect(await screen.findByText(/Request id/)).toBeTruthy();
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("row", { name: /correctness/ })).toBeTruthy();
  });

  it("keeps the rows, says they may be stale, and does not ask again when a next page fails", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators": ({ query }) =>
          query.has("cursor")
            ? new Promise((resolve) => {
                // Held as a real request is: a table never seen loading does not ask again.
                setTimeout(() => resolve(new ApiFailure(500, "internal", "broken")), 5);
              })
            : { items: [judge()], next_cursor: "page-2" },
      }),
    );

    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("row", { name: /correctness/ })).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo("GET /evaluators")).toHaveLength(2);
  });

  it("reads 50 at a time and asks for the next page by its cursor", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators": ({ query }) =>
          query.has("cursor")
            ? {
                items: [judge({ id: "00000000-0000-4000-8000-0000000000e2", name: "second page" })],
                next_cursor: null,
              }
            : { items: [judge()], next_cursor: "page-2" },
      }),
    );

    await screen.findByRole("row", { name: /second page/ });
    const requests = api.requestsTo("GET /evaluators");
    expect(requests[0]?.query.get("limit")).toBe("50");
    expect(requests[1]?.query.get("cursor")).toBe("page-2");
  });

  describe("after a write", () => {
    const pageRoutes = (extra: FakeRoutes) =>
      routes({
        "GET /evaluators": () => ({ items: [judge()], next_cursor: null }),
        "GET /evaluators/{evaluator_id}": () => judge(),
        "GET /evaluator-rules": () => ({ items: [], next_cursor: null }),
        ...extra,
      });

    async function openFromList() {
      fireEvent.click(await screen.findByRole("link", { name: "correctness" }));
      await screen.findByRole("heading", { name: "correctness" });
    }

    async function backToList() {
      fireEvent.click(screen.getByRole("link", { name: "All evaluators" }));
      await screen.findByRole("heading", { name: "Evaluators" });
    }

    it("reads the list again after a save", async () => {
      const { api } = renderApp(
        PAGE,
        pageRoutes({ "PUT /evaluators/{evaluator_id}": () => judge({ revision: 4 }) }),
      );
      await openFromList();
      fireEvent.click(screen.getByRole("button", { name: "Edit" }));
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await screen.findByText("Saved as revision 4.");

      await backToList();
      await waitFor(() => expect(api.requestsTo("GET /evaluators")).toHaveLength(2));
    });

    it("reads the list again after a delete", async () => {
      const { api } = renderApp(
        PAGE,
        pageRoutes({ "DELETE /evaluators/{evaluator_id}": () => undefined }),
      );
      await openFromList();
      fireEvent.click(screen.getByRole("button", { name: "Delete" }));
      const dialog = await screen.findByRole("dialog", { name: "Delete evaluator" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete evaluator" }));

      await screen.findByRole("heading", { name: "Evaluators" });
      await waitFor(() => expect(api.requestsTo("GET /evaluators")).toHaveLength(2));
    });

    it("reads the list again after a create", async () => {
      const { api, router } = renderApp(PAGE, pageRoutes({ "POST /evaluators": () => judge() }));
      await screen.findByRole("row", { name: /correctness/ });
      fireEvent.click(screen.getAllByRole("link", { name: "New evaluator" })[0] as HTMLElement);
      await screen.findByRole("form", { name: "Create evaluator" });
      fireEvent.change(screen.getByLabelText("Name"), { target: { value: "n" } });
      fireEvent.change(screen.getByLabelText("Model"), { target: { value: "m" } });
      fireEvent.click(screen.getByRole("button", { name: "Create evaluator" }));
      await waitFor(() => expect(router.state.location.pathname).toBe(`${PAGE}/${EVALUATOR_ID}`));

      await backToList();
      await waitFor(() => expect(api.requestsTo("GET /evaluators")).toHaveLength(2));
    });
  });
});
