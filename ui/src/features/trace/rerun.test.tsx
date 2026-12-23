import { focusManager } from "@tanstack/react-query";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  ROOTED_TRACE,
  TRACE_ID,
  WORKSPACE_ID,
  project,
  run,
  skeleton,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type Feedback = components["schemas"]["Feedback"];
type Credential = components["schemas"]["ProviderCredential"];
type ChatResult = components["schemas"]["CredentialChatResult"];

const STEP = "00000000-0000-4000-8000-0000000000a1";
const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}?step=${STEP}`;
const CHAT = "POST /provider-credentials/{credential_id}/chat";

const credential = (last: string, fields: Partial<Credential> = {}): Credential => ({
  id: `00000000-0000-4000-8000-0000000000${last}`,
  name: `credential ${last}`,
  provider: "openai_compatible",
  base_url: "https://llm.example/v1",
  extra_headers: {},
  default_model: null,
  created_at: "2026-11-07T00:00:00.000000Z",
  updated_at: "2026-11-07T00:00:00.000000Z",
  ...fields,
});

const answered = (fields: Partial<ChatResult> = {}): ChatResult => ({
  ok: true,
  model: "model-1",
  latency_ms: 1200,
  error: null,
  provider_status: 200,
  message: { role: "assistant", content: "Because it rained." },
  finish_reason: "stop",
  usage: { prompt_tokens: 20, completion_tokens: 5 },
  ...fields,
});

const INPUT = {
  messages: [
    { role: "system", content: "Be brief" },
    { role: "user", content: "Why?" },
  ],
  temperature: 0,
};

const routes = (extra: FakeRoutes = {}, step: Record<string, unknown> = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /traces/{trace_id}": () => ({
      trace_id: TRACE_ID,
      ...ROOTED_TRACE,
      runs: [skeleton({ id: STEP, name: "claude", run_type: "llm" })],
      run_count: 1,
    }),
    "GET /runs/{run_id}": () => ({
      ...run({ id: STEP, trace_id: TRACE_ID, name: "claude", run_type: "llm", model: "model-1" }),
      inputs: { offloaded: false, value: INPUT },
      outputs: { offloaded: false, value: { role: "assistant", content: "No idea." } },
      ...step,
    }),
    "POST /runs/query": () => ({ items: [], next_cursor: null }),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    "GET /provider-credentials": () => ({ items: [credential("c1"), credential("c2")] }),
    [CHAT]: () => answered(),
    ...extra,
  }) as FakeRoutes;

const panel = () => screen.findByRole("complementary", { name: "Step detail" });
const opener = async () =>
  within(await panel()).findByRole("button", { name: "Edit and run again" }, { timeout: 3000 });

/** Opens the form, with the credentials read. */
const form = async () => {
  fireEvent.click(await opener());
  const found = await screen.findByRole("form", { name: "Edit and run again" });
  await within(found).findByLabelText("Credential");
  return found;
};
const press = (name: string, box: HTMLElement) =>
  fireEvent.click(within(box).getByRole("button", { name }));
let restoreSize: () => void;

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
  restoreSize = giveElementsASize(1360, 860);
  focusManager.setFocused(true);
});

afterEach(() => {
  restoreSize();
  vi.unstubAllGlobals();
});

describe("a model step again, with other words", () => {
  it("sends the changed messages with the step's settings, and shows both answers", async () => {
    const { api } = renderApp(TRACE, routes());
    const box = await form();
    fireEvent.change(within(box).getByLabelText("system"), { target: { value: "Name a cause" } });
    press("Run it", box);
    const now = await within(box).findByRole("region", { name: "Now" });
    expect(within(now).getByText("Because it rained.")).toBeTruthy();
    expect(within(now).getByText("model-1 · 1.20 s · 25 tokens")).toBeTruthy();
    const before = within(box).getByRole("region", { name: "Before" });
    expect(within(before).getByText("No idea.")).toBeTruthy();
    const [sent] = api.requestsTo(CHAT);
    expect(sent?.path).toBe(`/provider-credentials/${credential("c1").id}/chat`);
    expect(sent?.body).toEqual({
      model: "model-1",
      temperature: 0,
      messages: [
        { role: "system", content: "Name a cause" },
        { role: "user", content: "Why?" },
      ],
    });
  });

  it("takes another credential and model, and an added system message", async () => {
    const { api } = renderApp(
      TRACE,
      routes(
        {
          "GET /provider-credentials": () => ({
            items: [credential("c1"), credential("c2", { default_model: "vendor/model-2" })],
          }),
        },
        { inputs: { offloaded: false, value: { prompt: "Why?" } } },
      ),
    );
    const box = await form();
    fireEvent.change(within(box).getByLabelText("Credential"), {
      target: { value: credential("c2").id },
    });
    expect(within(box).getByText("This credential's own model is vendor/model-2.")).toBeTruthy();
    fireEvent.change(within(box).getByLabelText("Model"), { target: { value: "vendor/model-2" } });
    press("Add a system message", box);
    fireEvent.change(within(box).getByLabelText("system"), { target: { value: "Be kind" } });
    press("Run it", box);
    await within(box).findByRole("region", { name: "Now" });
    const [sent] = api.requestsTo(CHAT);
    expect(sent?.path).toBe(`/provider-credentials/${credential("c2").id}/chat`);
    expect(sent?.body).toEqual({
      model: "vendor/model-2",
      messages: [
        { role: "system", content: "Be kind" },
        { role: "user", content: "Why?" },
      ],
    });
  });

  it("keeps the new answer as the one that was wanted", async () => {
    let kept: Feedback[] = [];
    const { api } = renderApp(
      TRACE,
      routes({
        "GET /feedback": () => ({ items: kept, next_cursor: null }),
        "POST /feedback": (request) => {
          const made = {
            ...(request.body as Feedback),
            target: "run",
            created_at: "2026-11-07T11:59:00.000000Z",
            modified_at: "2026-11-07T11:59:00.000000Z",
          } as Feedback;
          kept = [made];
          return made;
        },
      }),
    );
    const box = await form();
    press("Run it", box);
    await within(box).findByRole("region", { name: "Now" });
    press("Keep as the answer I wanted", box);
    expect(await within(box).findByText(/Kept above/)).toBeTruthy();
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({
      run_id: STEP,
      key: "correctness",
      score: 0,
      correction: "Because it rained.",
    });
    const verdict = within(await panel()).getByRole("region", { name: "Your verdict" });
    expect(await within(verdict).findByText("Because it rained.")).toBeTruthy();
  });

  it("copies what was sent, not what was typed since", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    renderApp(TRACE, routes());
    const box = await form();
    press("Run it", box);
    await within(box).findByRole("region", { name: "Now" });
    fireEvent.change(within(box).getByLabelText("user"), { target: { value: "Unsent" } });
    press("Copy the messages", box);
    expect(await within(box).findByText(/^Copied\./)).toBeTruthy();
    expect(JSON.parse(writeText.mock.calls[0]?.[0] ?? "")).toEqual(INPUT.messages);
  });

  it("says why the provider gave no answer, and what to look at", async () => {
    renderApp(
      TRACE,
      routes({
        [CHAT]: () =>
          answered({
            ok: false,
            error: "the provider answered 404",
            provider_status: 404,
            message: null,
            finish_reason: null,
            usage: null,
          }),
      }),
    );
    const box = await form();
    press("Run it", box);
    const alert = await within(box).findByRole("alert");
    expect(alert.textContent).toMatch(/^The provider answered 404\. Check that this provider/);
    expect(within(box).queryByRole("region", { name: "Now" })).toBeNull();
  });

  it("shows a refusal of orrery's own, and keeps what was typed", async () => {
    renderApp(TRACE, routes({ [CHAT]: () => new ApiFailure(422, "unprocessable", "no key") }));
    const box = await form();
    fireEvent.change(within(box).getByLabelText("user"), { target: { value: "Why now?" } });
    press("Run it", box);
    expect(await within(box).findByText("no key")).toBeTruthy();
    expect((within(box).getByLabelText("user") as HTMLTextAreaElement).value).toBe("Why now?");
  });

  it("points to Settings when there is no credential, and gives the keyboard back", async () => {
    renderApp(TRACE, routes({ "GET /provider-credentials": () => ({ items: [] }) }));
    fireEvent.click(await opener());
    const aside = await panel();
    const link = await within(aside).findByRole("link", { name: "Add one in Settings" });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/settings/credentials`);
    expect(within(aside).queryByRole("form", { name: "Edit and run again" })).toBeNull();
    await waitFor(() =>
      expect(document.activeElement).toBe(within(aside).getByRole("button", { name: "Close" })),
    );
    press("Close", aside);
    expect(document.activeElement).toBe(await opener());
  });

  const inputs = { offloaded: true, preview: '{"messages":[', size_bytes: 90_000 };
  const stored = (value: unknown) =>
    routes({ "GET /runs/{run_id}/payloads/{field}": () => value as never }, { inputs });

  it("reads a long input when it is asked to", async () => {
    const { api } = renderApp(TRACE, stored(INPUT));
    await opener();
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(0);
    const box = await form();
    expect((within(box).getByLabelText("user") as HTMLTextAreaElement).value).toBe("Why?");
  });

  it("says when a long input turns out to be no conversation", async () => {
    renderApp(TRACE, stored({ a: "1", b: "2" }));
    fireEvent.click(await opener());
    expect(await screen.findByText(/does not read as a conversation/)).toBeTruthy();
  });

  it.each([
    ["a tool", { run_type: "tool" }],
    ["an input that is no conversation", { inputs: { offloaded: false, value: { a: 1, b: 2 } } }],
    ["a step that still runs", { status: "pending", end_time: null }],
  ])("is not offered on %s", async (_, step) => {
    renderApp(TRACE, routes({}, step));
    expect(await within(await panel()).findByText("Output", {}, { timeout: 3000 })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Edit and run again" })).toBeNull();
  });
});
