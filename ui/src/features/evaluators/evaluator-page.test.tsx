import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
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
type Write = components["schemas"]["EvaluatorWrite"];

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
  vi.useRealTimers();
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

  it("reads the next page of rules by its cursor", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluator-rules": ({ query }) =>
          query.has("cursor")
            ? {
                items: [rule({ id: "00000000-0000-4000-8000-0000000000d2", name: "second rule" })],
                next_cursor: null,
              }
            : { items: [rule()], next_cursor: "rules-2" },
      }),
    );
    await screen.findByRole("row", { name: /second rule/ });
    expect(api.requestsTo("GET /evaluator-rules")[1]?.query.get("cursor")).toBe("rules-2");
  });

  it("does not read the credentials for a code evaluator", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ "GET /evaluators/{evaluator_id}": () => codeEvaluator() }),
    );
    await screen.findByRole("heading", { name: "word-count" });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(api.requestsTo("GET /provider-credentials")).toHaveLength(0);
  });

  it("says when a judge uses the default number of tokens", async () => {
    const { max_tokens: _dropped, ...config } = judge().config as Record<string, unknown>;
    renderApp(
      PAGE,
      routes({ "GET /evaluators/{evaluator_id}": () => judge({ config: config as never }) }),
    );
    expect(await screen.findByText("1,024 (default)")).toBeTruthy();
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

describe("editing an evaluator", () => {
  it("offers the form with its stored values, without a Kind control", async () => {
    renderApp(PAGE, routes());
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("correctness");
    expect((screen.getByLabelText("Model") as HTMLInputElement).value).toBe("gpt-4o-mini");
    expect(screen.queryByLabelText("Kind")).toBeNull();
    expect(screen.getByText(/It cannot change/)).toBeTruthy();
    expect(screen.getByText(/writes revision 4/)).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
  });

  it("saves as a new revision, puts the same kind, and returns to the definition", async () => {
    let stored = judge();
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => stored,
        "PUT /evaluators/{evaluator_id}": () => {
          stored = judge({ revision: 4, name: "correctness v4" });
          return stored;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "correctness v4" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByText("Saved as revision 4.")).toBeTruthy();
    expect(await screen.findByRole("heading", { name: "correctness v4" })).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Edit" }));
    const body = api.requestsTo("PUT /evaluators/{evaluator_id}")[0]?.body as Write;
    expect(body.kind).toBe("llm_judge");
    expect(body.config).toMatchObject({ model: "gpt-4o-mini", comment_field: "reason" });
  });

  it("reads the new revision after a save from a URL that named the old current one", async () => {
    let stored = judge();
    const { router } = renderApp(
      `${PAGE}?revision=3`,
      routes({
        "GET /evaluators/{evaluator_id}": () => stored,
        "PUT /evaluators/{evaluator_id}": () => {
          stored = judge({ revision: 4 });
          return stored;
        },
        "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision({ revision: 3 }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText("Saved as revision 4.");
    await waitFor(() => expect(router.state.location.search).toEqual({}));
    await waitFor(() => expect(screen.queryByText(", read-only")).toBeNull());
  });

  it("writes everything a judge has back through an edit it did not touch", async () => {
    const config = {
      messages: [
        { role: "system" as const, content: "You grade." },
        { role: "assistant" as const, content: "Understood." },
        { role: "user" as const, content: "{{inputs.q}}" },
      ],
      output_schema: { type: "object", properties: { correct: { type: "boolean" } } },
      comment_field: "correct",
      model: "stored-model",
      temperature: 0.7,
      max_tokens: 321,
      response_format: "json_object" as const,
    };
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () =>
          judge({ description: "kept words", config: config as never }),
        "PUT /evaluators/{evaluator_id}": () => judge({ revision: 4 }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    await screen.findByRole("option", { name: "openrouter main" });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.requestsTo("PUT /evaluators/{evaluator_id}")).toHaveLength(1));
    const body = api.requestsTo("PUT /evaluators/{evaluator_id}")[0]?.body as Write;
    expect(body).toEqual({
      name: "correctness",
      description: "kept words",
      kind: "llm_judge",
      provider_credential_id: credential().id,
      config,
    });
  });

  it("writes everything a code evaluator has back through an edit it did not touch", async () => {
    const config = {
      source: "def evaluate(run, example):\n    return {}\n",
      timeout_seconds: 7,
      memory_mb: 64,
    };
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () =>
          codeEvaluator({ description: "kept words", config, feedback_keys: ["a", "b"] }),
        "PUT /evaluators/{evaluator_id}": () => codeEvaluator({ revision: 2 }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.requestsTo("PUT /evaluators/{evaluator_id}")).toHaveLength(1));
    expect(api.requestsTo("PUT /evaluators/{evaluator_id}")[0]?.body).toEqual({
      name: "word-count",
      description: "kept words",
      kind: "code",
      config,
      feedback_keys: ["a", "b"],
    });
  });

  it("keeps a stored schema's exact text through an edit it did not touch", async () => {
    const text = JSON.stringify(judge()).replace(
      '"correct":{"type":"boolean","description":"Whether it is correct"}',
      '"correct":{"type":"number","maximum":1.10}',
    );
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => new RawReply(text),
        "PUT /evaluators/{evaluator_id}": () => judge({ revision: 4 }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.requestsTo("PUT /evaluators/{evaluator_id}")).toHaveLength(1));
    expect(api.requestsTo("PUT /evaluators/{evaluator_id}")[0]?.rawBody).toContain(
      '"maximum": 1.10',
    );
  });

  it("marks a refused field on the edit form and stays open", async () => {
    renderApp(
      PAGE,
      routes({
        "PUT /evaluators/{evaluator_id}": () =>
          new ApiFailure(400, "invalid_request", "must be 0 to 2", {
            details: { field: "config.temperature" },
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText("must be 0 to 2");
    expect(screen.getByLabelText("Temperature").getAttribute("aria-invalid")).toBe("true");
  });

  it("Cancel leaves the stored definition and hands focus back to Edit", async () => {
    renderApp(PAGE, routes());
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Edit" })),
    );
    expect(screen.queryByRole("form")).toBeNull();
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

  it("names the revision it reads with that revision's own name, keys and number", async () => {
    let answer: (reply: ReturnType<typeof revision>) => void = () => {};
    renderApp(
      `${PAGE}?revision=1`,
      routes({
        "GET /evaluators/{evaluator_id}": () =>
          judge({ name: "new-name", feedback_keys: ["new_key"], description: "the current words" }),
        "GET /evaluators/{evaluator_id}/revisions/{revision}": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    // Until the revision is here, nothing of the current one is passed off as it.
    await screen.findByRole("heading", { name: "new-name" });
    expect(screen.queryByText("new_key")).toBeNull();

    answer(revision({ name: "old-name", feedback_keys: ["old_key"] }));
    expect(await screen.findByRole("heading", { name: "old-name" })).toBeTruthy();
    expect(screen.getByText("old_key")).toBeTruthy();
    expect(screen.queryByText("new_key")).toBeNull();
    expect(screen.queryByText("the current words")).toBeNull();
    expect(screen.getByText("Revision", { selector: "dt" }).parentElement?.textContent).toBe(
      "Revision1",
    );
  });

  it("reads the revision the URL names", async () => {
    const { api } = renderApp(
      `${PAGE}?revision=2`,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision({ revision: 2 }),
      }),
    );
    await screen.findByText("the first prompt");
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")[0]?.path).toBe(
      `/evaluators/${EVALUATOR_ID}/revisions/2`,
    );
  });

  it("reads a revision once: it never changes", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      `${PAGE}?revision=2`,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision({ revision: 2 }),
      }),
    );
    await screen.findByText("the first prompt");
    fireEvent.click(screen.getByRole("link", { name: "Current" }));
    await screen.findByText(/, the current one/);
    await act(() => vi.advanceTimersByTimeAsync(6000));

    fireEvent.click(screen.getByRole("link", { name: "Older" }));
    await screen.findByText("the first prompt");
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(api.requestsTo("GET /evaluators/{evaluator_id}/revisions/{revision}")).toHaveLength(1);
  });

  it("goes to the current revision, with a clean URL, when its number is typed", async () => {
    const { router } = renderApp(
      `${PAGE}?revision=1`,
      routes({ "GET /evaluators/{evaluator_id}/revisions/{revision}": () => revision() }),
    );
    fireEvent.change(await screen.findByLabelText("Revision"), { target: { value: "3" } });
    fireEvent.click(screen.getByRole("button", { name: "Read" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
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

  it("keeps Read beside the field, whether or not the field shows an error", async () => {
    renderApp(PAGE, routes());
    const read = await screen.findByRole("button", { name: "Read" });
    expect(read.closest("form")?.classList.contains("items-start")).toBe(true);
    expect(read.previousElementSibling?.getAttribute("aria-hidden")).toBe("true");
  });

  it("forgets a refused number when the page moves to another revision by link", async () => {
    renderApp(
      `${PAGE}?revision=2`,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": ({ path }) =>
          revision({ revision: Number(path.split("/").at(-1)) }),
      }),
    );
    const field = (await screen.findByLabelText("Revision")) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "9" } });
    fireEvent.click(screen.getByRole("button", { name: "Read" }));
    await screen.findByText("Enter a number from 1 to 3.");

    fireEvent.click(screen.getByRole("link", { name: "Older" }));

    await waitFor(() => expect(field.value).toBe("1"));
    expect(screen.queryByText("Enter a number from 1 to 3.")).toBeNull();
  });

  it.each([
    ["Older", "revision=2", "Newer"],
    ["Newer", "revision=2", "Older"],
    ["Current", "revision=2", "Older"],
  ])("hands focus on when %s goes away with the end it reached", async (name, from, stays) => {
    renderApp(
      `${PAGE}?${from}`,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": ({ path }) =>
          revision({ revision: Number(path.split("/").at(-1)) }),
      }),
    );
    const link = await screen.findByRole("link", { name });
    link.focus();
    fireEvent.click(link);

    await waitFor(() => expect(screen.queryByRole("link", { name })).toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("link", { name: stays })),
    );
  });

  it("leaves focus on a link that stays", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}/revisions/{revision}": ({ path }) =>
          revision({ revision: Number(path.split("/").at(-1)) }),
      }),
    );
    const older = await screen.findByRole("link", { name: "Older" });
    older.focus();
    fireEvent.click(older);

    await screen.findByRole("link", { name: "Current" });
    expect(document.activeElement).toBe(screen.getByRole("link", { name: "Older" }));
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

  it("forgets the deleted evaluator, so nothing can show it again", async () => {
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "DELETE /evaluators/{evaluator_id}": () => undefined,
        "GET /evaluators": () => ({ items: [], next_cursor: null }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete evaluator" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete evaluator" }));

    await screen.findByRole("heading", { name: "Evaluators" });
    expect(queryClient.getQueryData([WORKSPACE_ID, "evaluator", EVALUATOR_ID])).toBeUndefined();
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
