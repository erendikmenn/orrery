import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { CREDENTIAL_ID, EVALUATOR_ID, credential, judge } from "../../test/evaluator-fixtures.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/evaluators/new`;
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

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const form = () => screen.findByRole("form", { name: "Create evaluator" });

function type(label: string | RegExp, value: string) {
  fireEvent.change(screen.getByLabelText(label), { target: { value } });
}

async function fillJudge() {
  await form();
  type("Name", "correctness");
  type("Content of message 1", "Grade: {{inputs.question}}");
  await screen.findByRole("option", { name: "openrouter main" });
  type("Model", "gpt-4o-mini");
  fireEvent.change(screen.getByLabelText("Credential"), {
    target: { value: CREDENTIAL_ID },
  });
}

const submit = () => fireEvent.click(screen.getByRole("button", { name: "Create evaluator" }));

describe("the new evaluator form", () => {
  it("creates a judge with the fields of the contract, its schema as typed, and opens it", async () => {
    const { api, router } = renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
    await fillJudge();
    type(
      "Output schema",
      '{"type":"object","properties":{"z":{"type":"number","maximum":1.10},"a":{"type":"string"}}}',
    );
    type("Comment field", "a");
    type("Temperature", "0.7");
    type("Max tokens", "256");

    submit();

    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`),
    );
    const [request] = api.requestsTo("POST /evaluators");
    const body = request?.body as Write;
    expect(body).toMatchObject({
      name: "correctness",
      kind: "llm_judge",
      provider_credential_id: CREDENTIAL_ID,
    });
    expect(body.feedback_keys).toBeUndefined();
    expect(body.config).toMatchObject({
      messages: [{ role: "user", content: "Grade: {{inputs.question}}" }],
      comment_field: "a",
      model: "gpt-4o-mini",
      temperature: 0.7,
      max_tokens: 256,
      response_format: "json_schema",
    });
    // The digits and key order of the schema go out as typed.
    const raw = request?.rawBody ?? "";
    expect(raw).toContain('"maximum":1.10');
    expect(raw.indexOf('"z"')).toBeLessThan(raw.indexOf('"a"'));
  });

  it("creates a code evaluator, says it is not a security boundary, and sends no credential", async () => {
    const { api } = renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
    await form();
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });

    expect(screen.getByText(/not a security boundary/)).toBeTruthy();
    expect(screen.queryByLabelText("Credential")).toBeNull();

    type("Name", "word-count");
    type("Source", "def evaluate(run, example):\n    return {}\n");
    type("Feedback keys", "words, length");
    type("Timeout (seconds)", "12");
    submit();

    await waitFor(() => expect(api.requestsTo("POST /evaluators")).toHaveLength(1));
    const body = api.requestsTo("POST /evaluators")[0]?.body as Write;
    expect(body.kind).toBe("code");
    expect(body.provider_credential_id).toBeUndefined();
    expect(body.feedback_keys).toEqual(["words", "length"]);
    expect(body.config).toMatchObject({
      source: "def evaluate(run, example):\n    return {}\n",
      timeout_seconds: 12,
    });
  });

  it("says which fields are required, and marks each for assistive technology too", async () => {
    renderApp(PAGE, routes());
    await form();
    await screen.findByRole("option", { name: "openrouter main" });
    expect(
      screen.getByText("Name, Output schema, Model and Credential are required."),
    ).toBeTruthy();
    for (const label of ["Name", "Output schema", "Model", "Credential"]) {
      expect(screen.getByLabelText(label).hasAttribute("required")).toBe(true);
    }
    // The contract and the server accept a message with empty content.
    expect(screen.getByLabelText("Content of message 1").hasAttribute("required")).toBe(false);
    expect(screen.getByLabelText("Description").hasAttribute("required")).toBe(false);
    expect(screen.getByLabelText("Comment field").hasAttribute("required")).toBe(false);

    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });
    expect(screen.getByText("Name, Source and Feedback keys are required.")).toBeTruthy();
    for (const label of ["Name", "Source", "Feedback keys"]) {
      expect(screen.getByLabelText(label).hasAttribute("required")).toBe(true);
    }
  });

  it("does not lose what was typed when the kind changes back", async () => {
    renderApp(PAGE, routes());
    await form();
    type("Content of message 1", "kept prompt");
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });
    type("Source", "kept source");
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "llm_judge" } });
    expect((screen.getByLabelText("Content of message 1") as HTMLTextAreaElement).value).toBe(
      "kept prompt",
    );
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });
    expect((screen.getByLabelText("Source") as HTMLTextAreaElement).value).toBe("kept source");
  });

  it("sends several messages in order, and removes one", async () => {
    const { api } = renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
    await fillJudge();
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    fireEvent.change(screen.getByLabelText("Role of message 1"), {
      target: { value: "system" },
    });
    type("Content of message 2", "the middle");
    type("Content of message 3", "the end");
    fireEvent.click(screen.getByRole("button", { name: "Remove message 2" }));
    submit();

    await waitFor(() => expect(api.requestsTo("POST /evaluators")).toHaveLength(1));
    const written = api.requestsTo("POST /evaluators")[0]?.body as Write;
    const config = written.config as { messages: unknown[] };
    expect(config.messages).toEqual([
      { role: "system", content: "Grade: {{inputs.question}}" },
      { role: "user", content: "the end" },
    ]);
  });

  it("hands focus to Add message when a message is removed", async () => {
    renderApp(PAGE, routes());
    await form();
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    const remove = screen.getByRole("button", { name: "Remove message 2" });
    remove.focus();
    fireEvent.click(remove);

    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Remove message 2" })).toBeNull(),
    );
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add message" }));
  });

  it("marks the message the server refused, by its details.field", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "config.messages[1].content: unknown variable", {
            details: { field: "config.messages[1].content" },
          }),
      }),
    );
    await fillJudge();
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    submit();

    const second = await screen.findByLabelText("Content of message 2");
    await waitFor(() => expect(second.getAttribute("aria-invalid")).toBe("true"));
    expect(screen.getByLabelText("Content of message 1").getAttribute("aria-invalid")).toBeNull();
    expect(screen.getByText(/unknown variable/)).toBeTruthy();
    expect(screen.getByText(/req-test/)).toBeTruthy();
  });

  it("keeps a refused message's mark on that message when another is removed", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "unknown variable", {
            details: { field: "config.messages[1].content" },
          }),
      }),
    );
    await fillJudge();
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    fireEvent.click(screen.getByRole("button", { name: "Add message" }));
    type("Content of message 2", "the refused one");
    type("Content of message 3", "another");
    submit();
    await screen.findByText("unknown variable");

    fireEvent.click(screen.getByRole("button", { name: "Remove message 1" }));

    const first = screen.getByLabelText("Content of message 1") as HTMLTextAreaElement;
    const second = screen.getByLabelText("Content of message 2") as HTMLTextAreaElement;
    expect(first.value).toBe("the refused one");
    expect(first.getAttribute("aria-invalid")).toBe("true");
    expect(second.getAttribute("aria-invalid")).toBeNull();
  });

  it.each([
    ["Name", "name"],
    ["Description", "description"],
    ["Comment field", "config.comment_field"],
    ["Model", "config.model"],
  ])("marks %s on a judge for a refusal of it, and shows why", async (label, field) => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "not this", { details: { field } }),
      }),
    );
    await fillJudge();
    submit();

    const message = await screen.findByText("not this");
    expect(screen.getByLabelText(label).getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByLabelText(label).getAttribute("aria-describedby")).toBe(message.id);
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it.each([
    ["Source", "config.source"],
    ["Feedback keys", "feedback_keys"],
    ["Timeout (seconds)", "config.timeout_seconds"],
    ["Memory (MB)", "config.memory_mb"],
  ])("marks %s on code for a refusal of it, and shows why", async (label, field) => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "not this", { details: { field } }),
      }),
    );
    await form();
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });
    type("Name", "c");
    type("Source", "def evaluate(run, example):\n    return {}\n");
    type("Feedback keys", "words");
    submit();

    await screen.findByText("not this");
    expect(screen.getByLabelText(label).getAttribute("aria-invalid")).toBe("true");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("says a refusal of the messages as a whole under the messages", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "needs a user message", {
            details: { field: "config.messages" },
          }),
      }),
    );
    await fillJudge();
    submit();

    const message = await screen.findByRole("alert");
    expect(message.textContent).toBe("needs a user message");
    expect(within(screen.getByRole("region", { name: "Messages" })).getByRole("alert")).toBe(
      message,
    );
  });

  it("sends no credential when none was chosen, so the server can say so", async () => {
    const { api } = renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
    await form();
    type("Name", "n");
    type("Model", "m");
    submit();

    await waitFor(() => expect(api.requestsTo("POST /evaluators")).toHaveLength(1));
    expect(api.requestsTo("POST /evaluators")[0]?.body).not.toHaveProperty(
      "provider_credential_id",
    );
  });

  it("sends a save once, however often it is pressed while on its way", async () => {
    const { api } = renderApp(PAGE, routes({ "POST /evaluators": () => new Promise(() => {}) }));
    await fillJudge();
    submit();
    const button = await screen.findByRole("button", { name: "Creating ..." });
    expect(button.getAttribute("aria-disabled")).toBe("true");

    fireEvent.submit(screen.getByRole("form", { name: "Create evaluator" }));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(api.requestsTo("POST /evaluators")).toHaveLength(1);
  });

  it("marks the keys field for a refusal of one key, and only there", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "feedback_keys[1]: repeated", {
            details: { field: "feedback_keys[1]" },
          }),
      }),
    );
    await form();
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "code" } });
    type("Name", "c");
    type("Source", "def evaluate(run, example):\n    return {}\n");
    type("Feedback keys", "a, a");
    submit();

    await screen.findByText("feedback_keys[1]: repeated");
    expect(screen.getByLabelText("Feedback keys").getAttribute("aria-invalid")).toBe("true");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("marks the output schema for a refusal inside it", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "bad property", {
            details: { field: "config.output_schema.properties.x" },
          }),
      }),
    );
    await fillJudge();
    submit();

    await screen.findByText("bad property");
    expect(screen.getByLabelText("Output schema").getAttribute("aria-invalid")).toBe("true");
  });

  it.each([
    ["Credential", "provider_credential_id"],
    ["Response format", "config.response_format"],
  ])("marks the %s select for a refusal of it, and ties the reason to it", async (label, field) => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(400, "invalid_request", "no good", { details: { field } }),
      }),
    );
    await fillJudge();
    submit();

    const message = await screen.findByText("no good");
    const select = screen.getByLabelText(label);
    expect(select.getAttribute("aria-invalid")).toBe("true");
    expect(select.getAttribute("aria-describedby")).toBe(message.id);
    expect(message.id).not.toBe("");
  });

  it("marks the name on a 409, where it was typed", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new ApiFailure(409, "conflict", "an evaluator of the workspace has this name"),
      }),
    );
    await fillJudge();
    submit();

    await screen.findByText("an evaluator of the workspace has this name");
    expect(screen.getByLabelText("Name").getAttribute("aria-invalid")).toBe("true");
  });

  describe("a refusal out of view", () => {
    function recordScrolls() {
      const scrolled: Element[] = [];
      vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function record(
        this: Element,
      ) {
        scrolled.push(this);
      });
      return scrolled;
    }

    it("comes into view when the server refuses, and focus stays on the button", async () => {
      const scrolled = recordScrolls();
      renderApp(
        PAGE,
        routes({
          "POST /evaluators": () =>
            new ApiFailure(409, "conflict", "an evaluator of the workspace has this name"),
        }),
      );
      await fillJudge();
      const button = screen.getByRole("button", { name: "Create evaluator" });
      button.focus();
      submit();

      const message = await screen.findByText("an evaluator of the workspace has this name");
      await waitFor(() => expect(scrolled).toContain(message));
      expect(document.activeElement).toBe(button);
    });

    it("comes into view when the browser refuses", async () => {
      const scrolled = recordScrolls();
      renderApp(PAGE, routes());
      await fillJudge();
      type("Output schema", "{not json");
      submit();

      const message = await screen.findByRole("alert");
      await waitFor(() => expect(scrolled).toContain(message));
    });

    it("does not move the page when nothing was refused", async () => {
      const scrolled = recordScrolls();
      renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
      await fillJudge();
      expect(scrolled).toHaveLength(0);
    });
  });

  it("says a credential that is gone beside the credential field", async () => {
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () => new ApiFailure(404, "not_found", "credential not found"),
      }),
    );
    await fillJudge();
    submit();
    const message = await screen.findByText("credential not found");
    expect(message.getAttribute("role")).toBe("alert");
  });

  it("shows a refusal with no control of its own, and keeps the form on a failure", async () => {
    let calls = 0;
    renderApp(
      PAGE,
      routes({
        "POST /evaluators": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broken") : judge();
        },
      }),
    );
    await fillJudge();
    submit();

    await screen.findByText(/Request id/);
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("correctness");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(calls).toBe(2));
  });

  it("refuses a schema that is not JSON without asking the server", async () => {
    const { api } = renderApp(PAGE, routes({ "POST /evaluators": () => judge() }));
    await fillJudge();
    type("Output schema", "{not json");
    submit();

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByLabelText("Output schema").getAttribute("aria-invalid")).toBe("true");
    expect(api.requestsTo("POST /evaluators")).toHaveLength(0);
  });

  it("links to settings when the workspace has no credential", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => ({ items: [] }),
      }),
    );
    await form();
    expect(await screen.findByRole("link", { name: "Add one in Settings" })).toBeTruthy();
    expect(screen.queryByLabelText("Credential")).toBeNull();
  });

  it("does not leave while a save is on its way", async () => {
    let answer: (reply: ReturnType<typeof judge>) => void = () => {};
    const { router } = renderApp(
      PAGE,
      routes({
        "POST /evaluators": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    await fillJudge();
    submit();
    const cancel = await screen.findByRole("button", { name: "Cancel" });
    await waitFor(() => expect(cancel.getAttribute("aria-disabled")).toBe("true"));

    fireEvent.click(cancel);
    expect(router.state.location.pathname).toBe(PAGE);
    answer(judge());
    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`),
    );
  });

  it("states what Cancel returns to, and keeps everything else reachable by label", async () => {
    const { router } = renderApp(
      PAGE,
      routes({ "GET /evaluators": () => ({ items: [judge()], next_cursor: null }) }),
    );
    await form();
    const form0 = await form();
    expect(within(form0).getByLabelText("Output schema")).toBeTruthy();
    fireEvent.click(within(form0).getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/evaluators`),
    );
  });
});
