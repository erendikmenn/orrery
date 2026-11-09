import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { DATASET_ID, dataset, version } from "../../test/dataset-fixtures.ts";
import { CREDENTIAL_ID, EVALUATOR_ID, credential, judge } from "../../test/evaluator-fixtures.ts";
import { EXPERIMENT_ID, comparison, runnerExperiment } from "../../test/experiment-fixtures.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const LIST = `/w/${WORKSPACE_ID}/experiments`;
const PAGE = `${LIST}/new`;
const READY = `${PAGE}?dataset=${DATASET_ID}`;
const START = /^Start experiment \(spends money through the credential\)$/;

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /datasets": () => ({ items: [dataset()], next_cursor: null }),
    "GET /datasets/{dataset_id}": () => dataset(),
    "GET /datasets/{dataset_id}/versions": () => ({
      items: [version(3, ["prod"]), version(2)],
      next_cursor: null,
    }),
    "GET /provider-credentials": () => ({ items: [credential()] }),
    "GET /evaluators": () => ({ items: [judge()], next_cursor: null }),
    "GET /experiments/{experiment_id}": () => runnerExperiment(),
    "POST /experiments/compare": () => comparison([]),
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

const form = () => screen.findByRole("form", { name: "Start experiment" });
const start = async () =>
  fireEvent.click(within(await form()).getByRole("button", { name: START }));

async function chooseCredential() {
  const select = await screen.findByRole("combobox", { name: /Credential/ });
  fireEvent.change(select, { target: { value: CREDENTIAL_ID } });
}

function typeMessage(text: string) {
  fireEvent.change(screen.getByLabelText("Content of message 1"), { target: { value: text } });
}

describe("the new experiment form", () => {
  it("says on the button that it spends money", async () => {
    renderApp(READY, routes());
    expect(within(await form()).getByRole("button", { name: START })).toBeTruthy();
  });

  it("ties what is required, and each limit, to its field", async () => {
    renderApp(READY, routes());
    await form();
    expect(screen.getByLabelText("Model").getAttribute("aria-required")).toBe("true");
    expect(screen.getByLabelText("Content of message 1").getAttribute("aria-required")).toBe(
      "true",
    );
    const described = (name: string) =>
      document.getElementById(screen.getByLabelText(name).getAttribute("aria-describedby") ?? "")
        ?.textContent;
    expect(described("Repetitions")).toBe("1 to 10 per example.");
    expect(described("Concurrency")).toBe("1 to 100 at once.");
  });

  it("puts Messages under Chat target in the outline", async () => {
    renderApp(READY, routes());
    const inForm = within(await form());
    expect(inForm.getByRole("heading", { name: "Chat target", level: 2 })).toBeTruthy();
    expect(inForm.getByRole("heading", { name: "Messages", level: 3 })).toBeTruthy();
  });

  it("asks for the picks not made, and sends nothing", async () => {
    const { api } = renderApp(PAGE, routes());
    await screen.findByRole("combobox", { name: /Credential/ });
    await start();
    expect(await screen.findByText("Choose a dataset.")).toBeTruthy();
    expect(screen.getByText("Choose a credential.")).toBeTruthy();
    expect(api.requestsTo("POST /experiments")).toHaveLength(0);
  });

  it("starts from the dataset of the URL", async () => {
    renderApp(READY, routes());
    const select = await screen.findByRole<HTMLSelectElement>("combobox", { name: /^Dataset/ });
    await waitFor(() => expect(select.value).toBe(DATASET_ID));
    expect(await screen.findByRole("combobox", { name: /Version or tag/ })).toBeTruthy();
  });

  it("fills in the credential's default model, without replacing a typed one", async () => {
    renderApp(READY, routes());
    await chooseCredential();
    const model = screen.getByLabelText("Model") as HTMLInputElement;
    expect(model.value).toBe("gpt-4o-mini");
    fireEvent.change(model, { target: { value: "my-model" } });
    await chooseCredential();
    expect(model.value).toBe("my-model");
  });

  it("lets a filled-in model follow the credential, and clears it for one without", async () => {
    const other = "00000000-0000-4000-8000-00000000abcd";
    const bare = "00000000-0000-4000-8000-00000000abce";
    renderApp(
      READY,
      routes({
        "GET /provider-credentials": () => ({
          items: [
            credential(),
            { ...credential(), id: other, name: "b", default_model: "other-model" },
            { ...credential(), id: bare, name: "c", default_model: null },
          ],
        }),
      }),
    );
    const select = await screen.findByRole("combobox", { name: /Credential/ });
    fireEvent.change(select, { target: { value: CREDENTIAL_ID } });
    const model = screen.getByLabelText("Model") as HTMLInputElement;
    expect(model.value).toBe("gpt-4o-mini");
    fireEvent.change(select, { target: { value: other } });
    await waitFor(() => expect(model.value).toBe("other-model"));
    fireEvent.change(select, { target: { value: bare } });
    await waitFor(() => expect(model.value).toBe(""));
  });

  it("sends the whole form and opens the experiment", async () => {
    const { api, router } = renderApp(
      READY,
      routes({ "POST /experiments": () => runnerExperiment() }),
    );
    await chooseCredential();
    typeMessage("Answer {{ inputs.question }}");
    const versions = await screen.findByRole("combobox", { name: /Version or tag/ });
    await within(versions).findByRole("option", { name: "Tag prod (version 3)" });
    fireEvent.change(versions, { target: { value: "tag:prod" } });
    fireEvent.click(await screen.findByRole("checkbox", { name: "hard" }));
    fireEvent.click(await screen.findByRole("checkbox", { name: "correctness" }));
    fireEvent.change(screen.getByLabelText("Repetitions"), { target: { value: "2" } });
    fireEvent.change(screen.getByLabelText("Concurrency"), { target: { value: "3" } });
    fireEvent.change(screen.getByLabelText("Temperature"), { target: { value: "0.5" } });
    await start();
    await waitFor(() => expect(router.state.location.pathname).toBe(`${LIST}/${EXPERIMENT_ID}`));
    expect(api.requestsTo("POST /experiments")[0]?.body).toEqual({
      dataset_id: DATASET_ID,
      dataset_tag: "prod",
      splits: ["hard"],
      target: {
        kind: "chat_completion",
        provider_credential_id: CREDENTIAL_ID,
        model: "gpt-4o-mini",
        messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
        temperature: 0.5,
      },
      evaluator_ids: [EVALUATOR_ID],
      repetitions: 2,
      max_concurrency: 3,
    });
  });

  it("forgets the version and splits of another dataset", async () => {
    const other = "00000000-0000-4000-8000-0000000000d9";
    renderApp(
      READY,
      routes({
        "GET /datasets": () => ({
          items: [dataset(), dataset({ id: other, name: "other", splits: [] })],
          next_cursor: null,
        }),
        "GET /datasets/{dataset_id}": ({ path }) =>
          path.endsWith(other) ? dataset({ id: other, name: "other", splits: [] }) : dataset(),
      }),
    );
    const versions = await screen.findByRole("combobox", { name: /Version or tag/ });
    await within(versions).findByRole("option", { name: "Version 2" });
    fireEvent.change(versions, { target: { value: "version:2" } });
    const select = screen.getByRole("combobox", { name: /^Dataset/ });
    await within(select).findByRole("option", { name: "other" });
    fireEvent.change(select, { target: { value: other } });
    await waitFor(() =>
      expect(
        screen.getByRole<HTMLSelectElement>("combobox", { name: /Version or tag/ }).value,
      ).toBe(""),
    );
    await waitFor(() => expect(screen.queryByRole("checkbox", { name: "hard" })).toBeNull());
  });

  it("marks what the server refuses on its own field", async () => {
    renderApp(
      READY,
      routes({
        "POST /experiments": () =>
          new ApiFailure(400, "invalid_request", "unknown variable root", {
            details: { field: "target.messages[0].content" },
          }),
      }),
    );
    await chooseCredential();
    typeMessage("{{ outputs.x }}");
    await start();
    const content = screen.getByLabelText("Content of message 1");
    await waitFor(() => expect(content.getAttribute("aria-invalid")).toBe("true"));
    expect(screen.getByText("unknown variable root")).toBeTruthy();
    expect(screen.getByText("req-test")).toBeTruthy();
  });

  it("marks a refused count", async () => {
    renderApp(
      READY,
      routes({
        "POST /experiments": () =>
          new ApiFailure(400, "invalid_request", "must be 1 to 10", {
            details: { field: "repetitions" },
          }),
      }),
    );
    await chooseCredential();
    await start();
    const field = screen.getByLabelText("Repetitions");
    await waitFor(() => expect(field.getAttribute("aria-invalid")).toBe("true"));
  });

  it("marks a taken name on Name", async () => {
    renderApp(
      READY,
      routes({
        "POST /experiments": () => new ApiFailure(409, "conflict", "that name is taken"),
      }),
    );
    await chooseCredential();
    await start();
    const name = screen.getByLabelText("Name");
    await waitFor(() => expect(name.getAttribute("aria-invalid")).toBe("true"));
    expect(screen.getByText("that name is taken")).toBeTruthy();
  });

  it("marks a gone credential on Credential", async () => {
    renderApp(
      READY,
      routes({
        "POST /experiments": () => new ApiFailure(404, "not_found", "no such credential"),
      }),
    );
    await chooseCredential();
    await start();
    expect(await screen.findByText("no such credential")).toBeTruthy();
    expect(screen.getByRole("combobox", { name: /Credential/ }).getAttribute("aria-invalid")).toBe(
      "true",
    );
  });

  it("marks a gone dataset on Dataset, and a gone evaluator on Evaluators", async () => {
    let kind = "dataset";
    renderApp(
      READY,
      routes({
        "POST /experiments": () => new ApiFailure(404, "not_found", `no such ${kind}`),
      }),
    );
    await chooseCredential();
    await start();
    expect(await screen.findByText("no such dataset")).toBeTruthy();
    expect(screen.getByRole("combobox", { name: /^Dataset/ }).getAttribute("aria-invalid")).toBe(
      "true",
    );
    kind = "evaluator";
    fireEvent.submit(await form());
    const evaluators = screen.getByRole("group", { name: "Evaluators" });
    expect(await within(evaluators).findByText("no such evaluator")).toBeTruthy();
  });

  it("marks a refusal of one evaluator on Evaluators", async () => {
    renderApp(
      READY,
      routes({
        "POST /experiments": () =>
          new ApiFailure(400, "invalid_request", "second evaluator refused", {
            details: { field: "evaluator_ids[1]" },
          }),
      }),
    );
    await chooseCredential();
    await start();
    const evaluators = screen.getByRole("group", { name: "Evaluators" });
    expect(await within(evaluators).findByText("second evaluator refused")).toBeTruthy();
  });

  it("marks a refused version or split on its field", async () => {
    let field = "dataset_version";
    renderApp(
      READY,
      routes({
        "POST /experiments": () =>
          new ApiFailure(400, "invalid_request", "refused here", { details: { field } }),
      }),
    );
    await chooseCredential();
    await screen.findByRole("group", { name: "Splits" });
    await start();
    const versions = await screen.findByRole("combobox", { name: /Version or tag/ });
    await waitFor(() => expect(versions.getAttribute("aria-invalid")).toBe("true"));
    field = "splits";
    fireEvent.submit(await form());
    const splits = screen.getByRole("group", { name: "Splits" });
    expect(await within(splits).findByText("refused here")).toBeTruthy();
  });

  it("starts one run however often the form is sent", async () => {
    const { api } = renderApp(READY, routes({ "POST /experiments": () => new Promise(() => {}) }));
    await chooseCredential();
    await start();
    await waitFor(() => expect(api.requestsTo("POST /experiments")).toHaveLength(1));
    fireEvent.submit(await form());
    fireEvent.submit(await form());
    await waitFor(() => expect(api.requestsTo("POST /experiments")).toHaveLength(1));
  });

  it("starts over when the dataset of the URL changes", async () => {
    const other = "00000000-0000-4000-8000-0000000000d9";
    const { router } = renderApp(
      READY,
      routes({
        "GET /datasets": () => ({
          items: [dataset(), dataset({ id: other, name: "other" })],
          next_cursor: null,
        }),
      }),
    );
    const select = await screen.findByRole<HTMLSelectElement>("combobox", { name: /^Dataset/ });
    await waitFor(() => expect(select.value).toBe(DATASET_ID));
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/experiments/new",
        params: { workspaceId: WORKSPACE_ID },
        search: { dataset: other },
      }),
    );
    await waitFor(() =>
      expect(screen.getByRole<HTMLSelectElement>("combobox", { name: /^Dataset/ }).value).toBe(
        other,
      ),
    );
  });

  it("goes back to the list on Cancel", async () => {
    const { router } = renderApp(READY, routes());
    fireEvent.click(within(await form()).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(router.state.location.pathname).toBe(LIST));
  });

  it("makes the list read again once a run has started", async () => {
    const { api, router } = renderApp(
      LIST,
      routes({
        "GET /experiments": () => ({ items: [runnerExperiment()], next_cursor: null }),
        "POST /experiments": () => runnerExperiment(),
      }),
    );
    await screen.findByRole("row", { name: /nightly run/ });
    const listReads = api.requestsTo("GET /experiments").length;
    fireEvent.click(screen.getByRole("link", { name: "New experiment" }));
    await chooseCredential();
    const datasetSelect = await screen.findByRole("combobox", { name: /^Dataset/ });
    await within(datasetSelect).findByRole("option", { name: "golden answers" });
    fireEvent.change(datasetSelect, { target: { value: DATASET_ID } });
    await start();
    await waitFor(() => expect(router.state.location.pathname).toBe(`${LIST}/${EXPERIMENT_ID}`));
    fireEvent.click(await screen.findByRole("link", { name: "All experiments" }));
    await waitFor(() =>
      expect(api.requestsTo("GET /experiments").length).toBeGreaterThan(listReads),
    );
  });

  it("keeps what was typed through a failure, and offers Try again", async () => {
    renderApp(
      READY,
      routes({ "POST /experiments": () => new ApiFailure(500, "internal", "broken") }),
    );
    await chooseCredential();
    typeMessage("keep me");
    await start();
    expect(await screen.findByRole("button", { name: /^Try again \(spends/ })).toBeTruthy();
    expect((screen.getByLabelText("Content of message 1") as HTMLTextAreaElement).value).toBe(
      "keep me",
    );
  });

  it("links to Settings when there is no credential", async () => {
    renderApp(READY, routes({ "GET /provider-credentials": () => ({ items: [] }) }));
    expect(await screen.findByText(/An experiment calls a model/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Add one in Settings" })).toBeTruthy();
  });

  it("says when there is no dataset to run over", async () => {
    renderApp(PAGE, routes({ "GET /datasets": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText(/An experiment runs over a dataset/)).toBeTruthy();
  });

  it("says when there are no evaluators, and does not need one", async () => {
    renderApp(READY, routes({ "GET /evaluators": () => ({ items: [], next_cursor: null }) }));
    expect(await screen.findByText(/would not be scored/)).toBeTruthy();
  });

  it("first says what it is loading", async () => {
    renderApp(
      READY,
      routes({
        "GET /evaluators": () => new Promise(() => {}),
        "GET /datasets/{dataset_id}/versions": () => new Promise(() => {}),
      }),
    );
    expect(await screen.findByText("Loading evaluators ...")).toBeTruthy();
    expect(await screen.findByText("Version: loading ...")).toBeTruthy();
  });

  it("shows a failed read of versions or evaluators in place", async () => {
    renderApp(
      READY,
      routes({
        "GET /evaluators": () => new ApiFailure(500, "internal", "broken evaluators"),
        "GET /datasets/{dataset_id}/versions": () =>
          new ApiFailure(500, "internal", "broken versions"),
      }),
    );
    expect(await screen.findByText("broken evaluators")).toBeTruthy();
    expect(await screen.findByText("broken versions")).toBeTruthy();
  });

  it("shows a failed read of the dataset where the splits go, and retries", async () => {
    let failing = true;
    renderApp(
      READY,
      routes({
        "GET /datasets/{dataset_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken dataset") : dataset(),
      }),
    );
    expect(await screen.findByText("broken dataset")).toBeTruthy();
    const retry = within(await form()).getByRole("button", { name: "Try again" });
    failing = false;
    retry.focus();
    fireEvent.click(retry);
    expect(await screen.findByRole("checkbox", { name: "hard" })).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("checkbox", { name: "base" }));
  });

  it("hands focus on when a retried dataset has no splits to tick", async () => {
    let failing = true;
    renderApp(
      READY,
      routes({
        "GET /datasets/{dataset_id}": () =>
          failing ? new ApiFailure(500, "internal", "broken dataset") : dataset({ splits: [] }),
      }),
    );
    expect(await screen.findByText("broken dataset")).toBeTruthy();
    const retry = within(await form()).getByRole("button", { name: "Try again" });
    failing = false;
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("combobox", { name: /^Dataset/ })),
    );
  });

  it("says the splits are loading", async () => {
    renderApp(READY, routes({ "GET /datasets/{dataset_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Splits: loading ...")).toBeTruthy();
  });

  it("reads more evaluators on demand", async () => {
    renderApp(
      READY,
      routes({
        "GET /evaluators": ({ query }) =>
          query.has("cursor")
            ? {
                items: [judge({ id: "00000000-0000-4000-8000-0000000000e9", name: "second" })],
                next_cursor: null,
              }
            : { items: [judge()], next_cursor: "page-2" },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Load more evaluators" }));
    expect(await screen.findByRole("checkbox", { name: "second" })).toBeTruthy();
  });
});
