import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes, RawReply } from "../../test/fake-api.ts";
import {
  EVALUATOR_ID,
  codeEvaluator,
  credential,
  judge,
  revision,
  rule,
} from "../../test/evaluator-fixtures.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /provider-credentials": () => ({ items: [credential()] }),
    "GET /evaluators/{evaluator_id}": () => judge(),
    "GET /evaluator-rules": () => ({ items: [], next_cursor: null }),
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

describe("an evaluator's page", () => {
  it("first says it is loading", async () => {
    renderApp(PAGE, routes({ "GET /evaluators/{evaluator_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says an unknown evaluator is not found here, with a way back", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () =>
          new ApiFailure(404, "not_found", "evaluator not found"),
      }),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All evaluators" })).toBeTruthy();
  });

  it("shows a judge's definition: messages, schema, model and the credential's name", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByRole("heading", { name: "correctness" })).toBeTruthy();
    expect(screen.getByText("Question: {{inputs.question}}")).toBeTruthy();
    expect(screen.getByText("gpt-4o-mini")).toBeTruthy();
    expect(await screen.findByText("openrouter main")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Output schema" }).textContent).toContain(
      '"correct"',
    );
    expect(screen.getByText("json_schema")).toBeTruthy();
  });

  it("keeps the digits of a stored schema on screen", async () => {
    const text = JSON.stringify(judge()).replace(
      '"correct":{"type":"boolean","description":"Whether it is correct"}',
      '"correct":{"type":"number","maximum":1.10}',
    );
    renderApp(PAGE, routes({ "GET /evaluators/{evaluator_id}": () => new RawReply(text) }));
    await screen.findByRole("heading", { name: "correctness" });
    expect(screen.getByRole("region", { name: "Output schema" }).textContent).toContain("1.10");
  });

  it("shows a code evaluator's source and limits, and that it is no security boundary", async () => {
    renderApp(PAGE, routes({ "GET /evaluators/{evaluator_id}": () => codeEvaluator() }));
    expect(await screen.findByRole("heading", { name: "word-count" })).toBeTruthy();
    expect(screen.getByRole("region", { name: "Source" }).textContent).toContain("def evaluate");
    expect(screen.getByText("30 s")).toBeTruthy();
    expect(screen.getByText("512 MB")).toBeTruthy();
    expect(screen.getByText(/not a security boundary/)).toBeTruthy();
  });

  it("shows a kind it does not know as stored, and offers no edit", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => ({
          ...judge(),
          kind: "decision" as never,
          config: { rules: [1] } as never,
        }),
      }),
    );
    expect(await screen.findByText("decision")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Configuration" }).textContent).toContain("rules");
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
  });

  it("shows the rules that use it, and links each", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": () => ({ items: [rule()], next_cursor: null }),
      }),
    );
    const row = await screen.findByRole("row", { name: /score every run/ });
    expect(within(row).getByText("0.5")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "score every run" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/rules/00000000-0000-4000-8000-0000000000d1`,
    );
    expect(api.requestsTo("GET /evaluator-rules")[0]?.query.get("evaluator_id")).toBe(EVALUATOR_ID);
  });

  it("says when no rule uses it", async () => {
    renderApp(PAGE, routes());
    expect(await screen.findByText("No rule uses this evaluator")).toBeTruthy();
  });

  it("shows the old data with a note when a refresh fails", async () => {
    let calls = 0;
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => {
          calls += 1;
          return calls === 1 ? judge() : new ApiFailure(500, "internal", "broken");
        },
      }),
    );
    await screen.findByRole("heading", { name: "correctness" });
    await queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "evaluator", EVALUATOR_ID] });
    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(screen.getByRole("heading", { name: "correctness" })).toBeTruthy();
  });
});

describe("reading earlier revisions", () => {
  it("does not read a revision until it is asked for", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision() }),
    );
    await screen.findByRole("heading", { name: "correctness" });
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")).toHaveLength(0);
  });

  it("opens an earlier revision read-only, by number, and offers the way back", async () => {
    const { api } = renderApp(
      `${PAGE}?revision=1`,
      routes({ "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision() }),
    );
    expect(await screen.findByText("the first prompt")).toBeTruthy();
    expect(screen.getByText("older-model")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
    // The test action always runs the current revision, so it is not offered here.
    expect(screen.queryByRole("button", { name: "Test" })).toBeNull();
    expect(screen.getByText(/, read-only/)).toBeTruthy();
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")[0]?.path).toBe(
      `/evaluators/${EVALUATOR_ID}/revisions/1`,
    );
    expect(screen.getByRole("link", { name: "Current" }).getAttribute("href")).toBe(PAGE);
    expect(screen.getByRole("link", { name: "Newer" }).getAttribute("href")).toBe(
      `${PAGE}?revision=2`,
    );
  });

  it("treats the current number as the current definition, with no extra read", async () => {
    const { api } = renderApp(
      `${PAGE}?revision=3`,
      routes({ "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision() }),
    );
    await screen.findByText(/, the current one/);
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")).toHaveLength(0);
  });

  it("reads a typed revision number, and refuses one out of range", async () => {
    const { router, api } = renderApp(
      PAGE,
      routes({ "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision() }),
    );
    const field = (await screen.findByLabelText("Revision")) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "9" } });
    fireEvent.click(screen.getByRole("button", { name: "Read" }));
    expect(await screen.findByText("Enter a number from 1 to 3.")).toBeTruthy();
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")).toHaveLength(0);

    fireEvent.change(field, { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: "Read" }));
    await waitFor(() => expect(router.state.location.search).toMatchObject({ revision: 1 }));
  });

  it("says an unknown revision is not found, and offers the current one", async () => {
    renderApp(
      `${PAGE}?revision=2`,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": () =>
          new ApiFailure(404, "not_found", "evaluator revision not found"),
      }),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "Read the current revision" }).getAttribute("href"),
    ).toBe(PAGE);
  });
});

describe("deleting an evaluator", () => {
  it("states that its rules are deleted too, and goes to the list", async () => {
    const { api, router } = renderApp(
      PAGE,
      routes({
        "DELETE /evaluators/{evaluator_id}": () => undefined,
        "GET /evaluators": () => ({ items: [], next_cursor: null }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete evaluator" });
    expect(within(dialog).getByText(/Its rules are deleted too/)).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete evaluator" }));
    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/evaluators`),
    );
    expect(api.requestsTo("DELETE /evaluators/{evaluator_id}")).toHaveLength(1);
  });

  it("keeps the dialog open with the reason on a failed delete", async () => {
    renderApp(
      PAGE,
      routes({
        "DELETE /evaluators/{evaluator_id}": () => new ApiFailure(500, "internal", "broken"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete evaluator" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete evaluator" }));
    await within(dialog).findByText(/Request id/);
    expect(within(dialog).getByRole("button", { name: "Try again" })).toBeTruthy();
  });
});
