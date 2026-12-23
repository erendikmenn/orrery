import { focusManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type Credential = components["schemas"]["ProviderCredential"];
type CredentialCreate = components["schemas"]["ProviderCredentialCreate"];
type CredentialUpdate = components["schemas"]["ProviderCredentialUpdate"];
type Job = components["schemas"]["Job"];

const PAGE = `/w/${WORKSPACE_ID}/settings/credentials`;
const SECRET = "sk-test-S3cretPart";
const ID = "00000000-0000-4000-8000-000000000201";
const OTHER_ID = "00000000-0000-4000-8000-000000000202";
const JOB_ID = "00000000-0000-4000-8000-000000000301";

const MASTER_KEY_MESSAGE =
  "provider credentials need ORRERY_MASTER_KEY, which this orrery is not configured with";
const UNDECRYPTABLE_MESSAGE =
  "the credential's secret cannot be decrypted (its data key was shredded, or wrapped by a master key this orrery lacks); store its api_key again";

function credential(fields: Partial<Credential> = {}): Credential {
  return {
    id: ID,
    name: "openrouter",
    provider: "openai_compatible",
    base_url: "https://openrouter.ai/api/v1",
    default_model: "gpt-4o-mini",
    extra_headers: { "X-Title": "orrery" },
    requests_per_minute: 60,
    tokens_per_minute: 100_000,
    created_at: "2026-11-01T00:00:00.000000Z",
    updated_at: "2026-11-01T00:00:00.000000Z",
    last_used_at: null,
    ...fields,
  };
}

function job(fields: Partial<Job> = {}): Job {
  return {
    id: JOB_ID,
    workspace_id: WORKSPACE_ID,
    kind: "credential_check",
    payload: { credential_id: ID },
    status: "queued",
    priority: "interactive",
    attempts: 0,
    max_attempts: 3,
    run_after: "2026-11-01T00:00:00.000000Z",
    idempotency_key: "k",
    usage: { prompt_tokens: 0, completion_tokens: 0, llm_calls: 0 },
    created_at: "2026-11-01T00:00:00.000000Z",
    updated_at: "2026-11-01T00:00:00.000000Z",
    ...fields,
  };
}

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  ...extra,
});

const withItems = (items: Credential[], extra: FakeRoutes = {}) =>
  routes({ "GET /provider-credentials": () => ({ items }), ...extra });

const table = () => screen.findByRole("table", { name: "Provider credentials" });
const field = (label: string) => screen.getByLabelText<HTMLInputElement>(label);
const type = (label: string, value: string) =>
  fireEvent.change(field(label), { target: { value } });

const openNew = async () => {
  fireEvent.click(await screen.findByRole("button", { name: "New credential" }));
  return screen.findByRole("dialog", { name: "New provider credential" });
};

const openEdit = async (name = "openrouter") => {
  fireEvent.click(await screen.findByRole("button", { name: `Edit ${name}` }));
  const dialog = await screen.findByRole("dialog", { name: "Edit credential" });
  await within(dialog).findByLabelText("Name");
  return dialog;
};

const openTestDialog = async (name = "openrouter") => {
  fireEvent.click(await screen.findByRole("button", { name: `Test ${name}` }));
  return screen.findByRole("dialog", { name: `Test ${name}` });
};

const fillRequired = () => {
  type("Name", "openai");
  type("Base URL, up to but not including /chat/completions", "https://api.openai.com/v1");
  type("API key", SECRET);
};

const submitForm = (dialog: HTMLElement) =>
  fireEvent.submit(dialog.querySelector("form") as HTMLFormElement);

/** Everything in the page's own memory that a secret must stay out of. */
function memoryDump(app: Pick<ReturnType<typeof renderApp>, "queryClient" | "router">): string {
  return JSON.stringify([
    app.queryClient
      .getQueryCache()
      .getAll()
      .map((query) => query.state),
    app.queryClient
      .getMutationCache()
      .getAll()
      .map((mutation) => mutation.state),
    app.router.state.location.href,
    { ...window.localStorage },
    { ...window.sessionStorage },
  ]);
}

const CONSOLE_METHODS = ["log", "info", "warn", "error", "debug"] as const;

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
  focusManager.setFocused(undefined);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the list of credentials", () => {
  it("shows name, base URL, default model, limits and last use, and has no secret to show", async () => {
    const used = new Date(Date.now() - 2 * 3_600_000).toISOString();
    renderApp(PAGE, withItems([credential({ last_used_at: used })]));

    const list = await table();
    const row = within(list).getAllByRole("row")[1] as HTMLElement;
    const cells = within(row).getAllByRole("cell");
    expect(cells[0]?.textContent).toBe("openrouter");
    expect(cells[1]?.textContent).toBe("https://openrouter.ai/api/v1");
    expect(cells[2]?.textContent).toBe("gpt-4o-mini");
    expect(cells[3]?.textContent).toBe("60");
    expect(cells[4]?.textContent).toBe("100,000");
    expect(cells[5]?.textContent).toBe("2 h ago");
    expect(
      within(list)
        .getAllByRole("columnheader")
        .map((head) => head.textContent),
    ).toEqual([
      "Name",
      "Base URL",
      "Default model",
      "Requests / min",
      "Tokens / min",
      "Last used",
      "Actions",
    ]);
  });

  it("draws an unset limit and model as missing, never as 0", async () => {
    renderApp(
      PAGE,
      withItems([
        credential({ default_model: null, requests_per_minute: null, tokens_per_minute: null }),
      ]),
    );

    const row = within(await table()).getAllByRole("row")[1] as HTMLElement;
    const cells = within(row).getAllByRole("cell");

    expect(cells[2]?.textContent).toBe("-");
    expect(cells[3]?.textContent).toBe("-");
    expect(cells[4]?.textContent).toBe("-");
  });

  it("is wide enough for its grid, so a row covers its buttons", async () => {
    renderApp(PAGE, withItems([credential()]));

    const list = await table();

    const floor = gridFloor(list.style.getPropertyValue("--table-grid"));
    expect(Number.parseInt(list.style.minWidth, 10)).toBeGreaterThanOrEqual(floor);
  });

  it("names each row's buttons, for a screen reader", async () => {
    renderApp(PAGE, withItems([credential()]));
    await table();

    expect(screen.getByRole("button", { name: "Test openrouter" }).textContent).toBe("Test");
    expect(screen.getByRole("button", { name: "Edit openrouter" }).textContent).toBe("Edit");
    expect(screen.getByRole("button", { name: "Delete openrouter" }).textContent).toBe("Delete");
  });
});

describe("adding a credential", () => {
  it("posts what was typed, with the secret and the one provider, and no empty options", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([], { "POST /provider-credentials": () => credential() }),
    );
    const dialog = await openNew();
    type("Name", " openai ");
    type("Base URL, up to but not including /chat/completions", " https://api.openai.com/v1 ");
    type("API key", SECRET);

    submitForm(dialog);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("POST /provider-credentials")[0]?.body).toEqual({
      name: "openai",
      provider: "openai_compatible",
      base_url: "https://api.openai.com/v1",
      api_key: SECRET,
    });
  });

  it("offers no provider selector, as the provider has one value", async () => {
    renderApp(PAGE, withItems([]));

    const dialog = await openNew();

    expect(within(dialog).queryByRole("combobox")).toBeNull();
    expect(within(dialog).queryByText(/provider type/i)).toBeNull();
  });

  it("keeps two added headers apart when the list refreshes between them", async () => {
    let items = [credential()];
    const { queryClient } = renderApp(
      PAGE,
      withItems([], { "GET /provider-credentials": () => ({ items }) }),
    );
    const dialog = await openNew();
    fillRequired();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove header 1" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
    items = [credential(), credential({ id: OTHER_ID, name: "newer" })];
    await act(() => queryClient.invalidateQueries());
    await screen.findByText("newer");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
    type("Header 1 name", "X-One");
    type("Header 2 name", "X-Two");
    expect(within(dialog).getByLabelText("Header 1 name")).toHaveProperty("value", "X-One");
    expect(within(dialog).getByLabelText("Header 2 name")).toHaveProperty("value", "X-Two");
  });

  it("sends the model, the headers and the limits as numbers", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([], { "POST /provider-credentials": () => credential() }),
    );
    const dialog = await openNew();
    fillRequired();
    type("Default model (optional)", "gpt-4o-mini");
    type("Requests per minute (optional)", "60");
    type("Tokens per minute (optional)", "100000");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
    type("Header 1 name", "X-Title");
    type("Header 1 value", "orrery");

    submitForm(dialog);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("POST /provider-credentials")[0]?.body as CredentialCreate).toEqual({
      name: "openai",
      provider: "openai_compatible",
      base_url: "https://api.openai.com/v1",
      default_model: "gpt-4o-mini",
      extra_headers: { "X-Title": "orrery" },
      requests_per_minute: 60,
      tokens_per_minute: 100_000,
      api_key: SECRET,
    });
  });

  it("says so afterwards, lists it, and keeps focus on the page", async () => {
    const items: Credential[] = [];
    renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => ({ items }),
        "POST /provider-credentials": () => {
          items.push(credential({ name: "openai" }));
          return credential({ name: "openai" });
        },
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);

    await screen.findByText("Credential openai added.");
    expect(within(await table()).getByText("openai")).toBeTruthy();
  });

  it("marks the field a 400 names, and keeps what was typed, the key included", async () => {
    renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () =>
          new ApiFailure(400, "invalid_request", "must be https", {
            details: { field: "base_url" },
          }),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("must be https");
    expect(
      field("Base URL, up to but not including /chat/completions").getAttribute("aria-invalid"),
    ).toBe("true");
    expect(screen.getByText("req-test")).toBeTruthy();
    expect(field("Name").value).toBe("openai");
    expect(field("API key").value).toBe(SECRET);
  });

  it("marks the key field with the server's refusal of the key", async () => {
    renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () =>
          new ApiFailure(400, "invalid_request", "must be 1 to 4096 bytes", {
            details: { field: "api_key" },
          }),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);

    expect((await within(dialog).findByRole("alert")).textContent).toBe("must be 1 to 4096 bytes");
    expect(field("API key").getAttribute("aria-invalid")).toBe("true");
  });

  describe("a refusal the eye may not reach, at the top of a long form on a phone", () => {
    const scrolledTo = () => {
      const scrolled: Element[] = [];
      vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function record(
        this: Element,
      ) {
        scrolled.push(this);
      });
      return scrolled;
    };

    it("moves focus to the field the server names, and shows its message", async () => {
      const scrolled = scrolledTo();
      renderApp(
        PAGE,
        withItems([], {
          "POST /provider-credentials": () =>
            new ApiFailure(400, "invalid_request", "must be https", {
              details: { field: "base_url" },
            }),
        }),
      );
      const dialog = await openNew();
      fillRequired();
      within(dialog).getByRole("button", { name: "Save credential" }).focus();

      submitForm(dialog);

      const alert = await within(dialog).findByRole("alert");
      await waitFor(() =>
        expect(document.activeElement).toBe(
          field("Base URL, up to but not including /chat/completions"),
        ),
      );
      expect(scrolled).toEqual([alert]);
    });

    it("moves focus again each time a local check refuses the same field", async () => {
      const scrolled = scrolledTo();
      renderApp(PAGE, withItems([]));
      const dialog = await openNew();
      type("Name", "openai");
      type("Base URL, up to but not including /chat/completions", "https://api.openai.com/v1");
      type("API key", "   ");
      const save = within(dialog).getByRole("button", { name: "Save credential" });
      save.focus();

      submitForm(dialog);
      await within(dialog).findByText("Enter the provider's API key.");
      await waitFor(() => expect(document.activeElement).toBe(field("API key")));

      save.focus();
      submitForm(dialog);

      await waitFor(() => expect(document.activeElement).toBe(field("API key")));
      expect(scrolled).toHaveLength(2);
    });

    it("shows a problem with the headers, which has no one field to focus", async () => {
      const scrolled = scrolledTo();
      renderApp(PAGE, withItems([]));
      const dialog = await openNew();
      fillRequired();
      fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
      type("Header 1 value", "no name");
      const save = within(dialog).getByRole("button", { name: "Save credential" });
      save.focus();

      submitForm(dialog);

      const alert = await within(dialog).findByText("A header with a value needs a name.");
      await waitFor(() => expect(scrolled).toEqual([alert]));
      expect(document.activeElement).toBe(save);
    });

    it("leaves focus on Save when the failure is not about a field", async () => {
      const scrolled = scrolledTo();
      renderApp(
        PAGE,
        withItems([], {
          "POST /provider-credentials": () => new ApiFailure(500, "internal", "storage failed"),
        }),
      );
      const dialog = await openNew();
      fillRequired();
      const save = within(dialog).getByRole("button", { name: "Save credential" });
      save.focus();

      submitForm(dialog);

      await within(dialog).findByText("storage failed");
      await waitFor(() => expect(scrolled).toHaveLength(1));
      expect(document.activeElement).toBe(save);
    });
  });

  it("refuses a key of spaces without asking the server", async () => {
    const { api } = renderApp(PAGE, withItems([]));
    const dialog = await openNew();
    type("Name", "openai");
    type("Base URL, up to but not including /chat/completions", "https://api.openai.com/v1");
    type("API key", "   ");

    submitForm(dialog);

    expect(await within(dialog).findByText("Enter the provider's API key.")).toBeTruthy();
    expect(api.requestsTo("POST /provider-credentials")).toHaveLength(0);
  });

  it("never retries a failed save, and Try again sends the key that is still typed", async () => {
    let answers = 0;
    const { api } = renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () => {
          answers += 1;
          return answers === 1 ? new ApiFailure(500, "internal", "storage failed") : credential();
        },
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);
    const retry = await within(dialog).findByRole("button", { name: "Try again" });
    expect(api.requestsTo("POST /provider-credentials")).toHaveLength(1);

    fireEvent.click(retry);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const second = api.requestsTo("POST /provider-credentials")[1]?.body as CredentialCreate;
    expect(second.api_key).toBe(SECRET);
  });

  it("sends one request when submitted twice, and cannot be left while saving", async () => {
    let release: () => void = () => {};
    const { api } = renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () =>
          new Promise<Credential>((resolve) => {
            release = () => resolve(credential());
          }),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);
    await within(dialog).findByRole("button", { name: "Saving ..." });
    submitForm(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

    expect(screen.getByRole("dialog")).toBe(dialog);
    release();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("POST /provider-credentials")).toHaveLength(1);
  });

  it("shows a taken name in the dialog and reads the list again", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () =>
          new ApiFailure(409, "conflict", "a credential of the workspace has this name"),
      }),
    );
    const dialog = await openNew();
    fillRequired();
    const reads = api.requestsTo("GET /provider-credentials").length;

    submitForm(dialog);

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("has this name");
    await waitFor(() =>
      expect(api.requestsTo("GET /provider-credentials").length).toBeGreaterThan(reads),
    );
  });

  it("says an operator must set the master key, and offers no retry", async () => {
    renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () => new ApiFailure(503, "unavailable", MASTER_KEY_MESSAGE),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("An operator is needed");
    expect(alert.textContent).toContain("ORRERY_MASTER_KEY");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
  });

  describe("extra headers", () => {
    it("drops a row left blank", async () => {
      const { api } = renderApp(
        PAGE,
        withItems([], { "POST /provider-credentials": () => credential() }),
      );
      const dialog = await openNew();
      fillRequired();
      fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));

      submitForm(dialog);

      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      const body = api.requestsTo("POST /provider-credentials")[0]?.body as CredentialCreate;
      expect(body.extra_headers).toBeUndefined();
    });

    it("refuses a value with no name, and two names that differ only by case", async () => {
      const { api } = renderApp(PAGE, withItems([]));
      const dialog = await openNew();
      fillRequired();
      fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
      type("Header 1 value", "orrery");

      submitForm(dialog);
      expect(await within(dialog).findByRole("alert")).toBeTruthy();
      expect(within(dialog).getByRole("alert").textContent).toContain("needs a name");

      type("Header 1 name", "X-Title");
      fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
      type("Header 2 name", "x-title");
      type("Header 2 value", "other");
      submitForm(dialog);

      await within(dialog).findByText(/Two headers are named x-title/);
      expect(api.requestsTo("POST /provider-credentials")).toHaveLength(0);
    });

    it("marks a header the server refuses on the headers", async () => {
      renderApp(
        PAGE,
        withItems([], {
          "POST /provider-credentials": () =>
            new ApiFailure(400, "invalid_request", "cannot be set", {
              details: { field: "extra_headers" },
            }),
        }),
      );
      const dialog = await openNew();
      fillRequired();
      fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
      type("Header 1 name", "Authorization");
      type("Header 1 value", "Bearer x");

      submitForm(dialog);

      const alert = await within(dialog).findByRole("alert");
      expect(alert.textContent).toBe("cannot be set");
      expect(screen.getByText("req-test")).toBeTruthy();
    });

    it("removes a row and hands focus to Add header, which stays", async () => {
      renderApp(PAGE, withItems([]));
      const dialog = await openNew();
      const add = within(dialog).getByRole("button", { name: "Add header" });
      fireEvent.click(add);
      type("Header 1 name", "X-One");
      const remove = within(dialog).getByRole("button", { name: "Remove header 1" });
      remove.focus();

      fireEvent.click(remove);

      await waitFor(() => expect(within(dialog).queryByLabelText("Header 1 name")).toBeNull());
      expect(document.activeElement).toBe(add);
    });

    it("says the headers are not for secrets", async () => {
      renderApp(PAGE, withItems([]));

      const dialog = await openNew();

      expect(within(dialog).getByText(/They are not for secrets/)).toBeTruthy();
    });
  });
});

describe("the secret", () => {
  it("is a masked input, offered to no autofill, with no name a form could send", async () => {
    renderApp(PAGE, withItems([]));
    await openNew();

    const input = field("API key");

    expect(input.type).toBe("password");
    expect(input.getAttribute("autocomplete")).toBe("off");
    expect(input.hasAttribute("name")).toBe(false);
  });

  it("stays out of the DOM's markup while it is typed", async () => {
    renderApp(PAGE, withItems([]));
    await openNew();

    type("API key", SECRET);

    expect(field("API key").value).toBe(SECRET);
    expect(field("API key").getAttribute("value")).toBeNull();
    expect(document.documentElement.outerHTML).not.toContain(SECRET);
    expect(document.documentElement.outerHTML).not.toContain("S3cretPart");
  });

  it("is not in a cache, the URL, storage or the markup after a save", async () => {
    const app = renderApp(
      PAGE,
      withItems([], { "POST /provider-credentials": () => credential() }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);

    await screen.findByText("Credential openai added.");
    expect(memoryDump(app)).not.toContain("S3cretPart");
    expect(document.documentElement.outerHTML).not.toContain("S3cretPart");
  });

  it("is not kept by a failed save, and leaves no request's URL or headers", async () => {
    const app = renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () => new ApiFailure(500, "internal", "storage failed"),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);
    await within(dialog).findByRole("alert");

    expect(memoryDump(app)).not.toContain("S3cretPart");
    for (const request of app.api.requests) {
      expect(request.path + request.query.toString()).not.toContain("S3cretPart");
      expect(JSON.stringify([...request.headers.entries()])).not.toContain("S3cretPart");
    }
  });

  it("is never written to the console", async () => {
    const spies = CONSOLE_METHODS.map((method) => vi.spyOn(console, method));
    renderApp(
      PAGE,
      withItems([], {
        "POST /provider-credentials": () => new ApiFailure(500, "internal", "storage failed"),
      }),
    );
    const dialog = await openNew();
    fillRequired();

    submitForm(dialog);
    await within(dialog).findByRole("alert");

    const printed = JSON.stringify(spies.flatMap((spy) => spy.mock.calls));
    expect(printed).not.toContain("S3cretPart");
  });

  it("is gone once the dialog is cancelled, and a new dialog starts empty", async () => {
    renderApp(PAGE, withItems([]));
    const first = await openNew();
    fillRequired();

    fireEvent.click(within(first).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.documentElement.outerHTML).not.toContain("S3cretPart");

    await openNew();
    expect(field("API key").value).toBe("");
  });

  it("is gone as well when the browser closes the dialog, as Escape does", async () => {
    renderApp(PAGE, withItems([]));
    const dialog = (await openNew()) as HTMLDialogElement;
    type("API key", SECRET);

    act(() => dialog.close());

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.documentElement.outerHTML).not.toContain("S3cretPart");
  });
});

describe("editing a credential", () => {
  const stored = credential();

  it("reads the credential again, fills the form, and leaves the key empty", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], { "GET /provider-credentials/{credential_id}": () => stored }),
    );

    await openEdit();

    expect(api.requestsTo("GET /provider-credentials/{credential_id}")).toHaveLength(1);
    expect(field("Name").value).toBe("openrouter");
    expect(field("Default model (optional)").value).toBe("gpt-4o-mini");
    expect(field("Requests per minute (optional)").value).toBe("60");
    expect(field("Tokens per minute (optional)").value).toBe("100000");
    expect(field("Header 1 name").value).toBe("X-Title");
    expect(field("Header 1 value").value).toBe("orrery");
    expect(field("New API key (empty keeps the stored one)").value).toBe("");
    expect(field("New API key (empty keeps the stored one)").required).toBe(false);
  });

  it("does not take the form from an earlier read", async () => {
    let name = "first";
    renderApp(
      PAGE,
      withItems([credential({ name: "listed" })], {
        "GET /provider-credentials/{credential_id}": () => credential({ name }),
      }),
    );
    const first = await openEdit("listed");
    expect(field("Name").value).toBe("first");
    fireEvent.click(within(first).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    name = "second";
    await openEdit("listed");

    expect(field("Name").value).toBe("second");
  });

  it("patches only what changed, as a merge patch, and no key when none is given", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => credential({ name: "renamed" }),
      }),
    );
    const dialog = await openEdit();
    type("Name", "renamed");

    submitForm(dialog);

    await screen.findByText("Credential renamed saved.");
    const request = api.requestsTo("PATCH /provider-credentials/{credential_id}")[0];
    expect(request?.body).toEqual({ name: "renamed" });
    expect(request?.headers.get("content-type")).toBe("application/merge-patch+json");
  });

  it("does not write back a field that someone else changed while the dialog was open", async () => {
    let reads = 0;
    let answers = 0;
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => {
          reads += 1;
          return credential({ requests_per_minute: reads === 1 ? 60 : 120 });
        },
        "PATCH /provider-credentials/{credential_id}": () => {
          answers += 1;
          return answers === 1
            ? new ApiFailure(409, "conflict", "that name is taken")
            : credential({ name: "free" });
        },
      }),
    );
    const dialog = await openEdit();
    type("Name", "taken");
    submitForm(dialog);
    await within(dialog).findByText(/that name is taken/);
    await waitFor(() => expect(reads).toBe(2));
    // The form keeps what it was filled in with, whatever the later read said.
    expect(field("Requests per minute (optional)").value).toBe("60");

    type("Name", "free");
    submitForm(dialog);

    await screen.findByText("Credential free saved.");
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")[1]?.body).toEqual({
      name: "free",
    });
  });

  it("rotates when the key is filled in, and says the key was replaced", async () => {
    const app = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => stored,
      }),
    );
    const dialog = await openEdit();
    type("New API key (empty keeps the stored one)", SECRET);

    submitForm(dialog);

    await screen.findByText("Credential openrouter saved, and its key replaced.");
    const request = app.api.requestsTo("PATCH /provider-credentials/{credential_id}")[0];
    expect(request?.body).toEqual({ api_key: SECRET });
    expect(memoryDump(app)).not.toContain("S3cretPart");
  });

  it("refuses a new key of spaces, and leaves the stored one alone", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], { "GET /provider-credentials/{credential_id}": () => stored }),
    );
    const dialog = await openEdit();
    type("New API key (empty keeps the stored one)", "  ");

    submitForm(dialog);

    expect(await within(dialog).findByText(/leave this empty/)).toBeTruthy();
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")).toHaveLength(0);
  });

  it("clears a model and limits with an explicit null", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => stored,
      }),
    );
    const dialog = await openEdit();
    type("Default model (optional)", "");
    type("Requests per minute (optional)", "");
    type("Tokens per minute (optional)", "");

    submitForm(dialog);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const body = api.requestsTo("PATCH /provider-credentials/{credential_id}")[0]
      ?.body as CredentialUpdate;
    expect(body).toEqual({
      default_model: null,
      requests_per_minute: null,
      tokens_per_minute: null,
    });
  });

  it("sends the whole set of headers when one changes, and an empty set for none", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => stored,
      }),
    );
    const dialog = await openEdit();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add header" }));
    type("Header 2 name", "HTTP-Referer");
    type("Header 2 value", "https://orrery.dev");

    submitForm(dialog);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")[0]?.body).toEqual({
      extra_headers: { "X-Title": "orrery", "HTTP-Referer": "https://orrery.dev" },
    });

    const again = await openEdit();
    fireEvent.click(within(again).getByRole("button", { name: "Remove header 1" }));
    submitForm(again);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")[1]?.body).toEqual({
      extra_headers: {},
    });
  });

  it("sends the headers when only a header's value changed", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => stored,
      }),
    );
    const dialog = await openEdit();
    type("Header 1 value", "changed");

    submitForm(dialog);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")[0]?.body).toEqual({
      extra_headers: { "X-Title": "changed" },
    });
  });

  it("saves nothing when nothing changed, and says so", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], { "GET /provider-credentials/{credential_id}": () => stored }),
    );
    const dialog = await openEdit();

    submitForm(dialog);

    await screen.findByText("Credential openrouter not changed.");
    expect(api.requestsTo("PATCH /provider-credentials/{credential_id}")).toHaveLength(0);
  });

  it("can be closed while the read is on its way, as a touch screen has no Escape", async () => {
    let release: (value: Credential) => void = () => {};
    renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () =>
          new Promise<Credential>((resolve) => {
            release = resolve;
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit credential" });
    await within(dialog).findByText("Loading ...");

    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    release(stored);
  });

  it("gives Close's focus to the first field once the read has arrived", async () => {
    let release: (value: Credential) => void = () => {};
    renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () =>
          new Promise<Credential>((resolve) => {
            release = resolve;
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit credential" });
    within(dialog).getByRole("button", { name: "Close" }).focus();

    release(stored);

    const name = await within(dialog).findByLabelText("Name");
    await waitFor(() => expect(document.activeElement).toBe(name));
    expect(within(dialog).queryByRole("button", { name: "Close" })).toBeNull();
  });

  it("leaves the Edit button in place while it edits, for focus to come back to", async () => {
    renderApp(
      PAGE,
      withItems([stored], { "GET /provider-credentials/{credential_id}": () => stored }),
    );
    const opener = await screen.findByRole("button", { name: "Edit openrouter" });

    fireEvent.click(opener);
    const dialog = await screen.findByRole("dialog", { name: "Edit credential" });
    const cancel = await within(dialog).findByRole("button", { name: "Cancel" });

    expect(opener.isConnected).toBe(true);
    fireEvent.click(cancel);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(opener.isConnected).toBe(true);
  });

  it("says when the credential is no longer there", async () => {
    renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () =>
          new ApiFailure(404, "not_found", "no such credential"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Edit openrouter" }));

    const alert = await screen.findByRole("alert");

    expect(alert.textContent).toContain("Not found in this workspace");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("marks the field a failed patch names, and reads the list again on a 404", async () => {
    let answers = 0;
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        "GET /provider-credentials/{credential_id}": () => stored,
        "PATCH /provider-credentials/{credential_id}": () => {
          answers += 1;
          return answers === 1
            ? new ApiFailure(400, "invalid_request", "must be 1 to 1000000", {
                details: { field: "requests_per_minute" },
              })
            : new ApiFailure(404, "not_found", "no such credential");
        },
      }),
    );
    const dialog = await openEdit();
    type("Requests per minute (optional)", "2000000");

    submitForm(dialog);
    expect((await within(dialog).findByRole("alert")).textContent).toBe("must be 1 to 1000000");
    expect(field("Requests per minute (optional)").getAttribute("aria-invalid")).toBe("true");

    const reads = api.requestsTo("GET /provider-credentials").length;
    submitForm(dialog);
    await within(dialog).findByText("Not found in this workspace");
    await waitFor(() =>
      expect(api.requestsTo("GET /provider-credentials").length).toBeGreaterThan(reads),
    );
  });
});

describe("testing a credential", () => {
  const stored = credential();
  const POST_TEST = "POST /provider-credentials/{credential_id}/test" as const;

  it("makes no call until the button that says it spends money is pressed", async () => {
    const { api } = renderApp(PAGE, withItems([stored]));

    const dialog = await openTestDialog();

    expect(within(dialog).getByRole("button", { name: /spends money/ })).toBeTruthy();
    expect(within(dialog).getByText(/The provider charges for it/)).toBeTruthy();
    expect(api.requestsTo(POST_TEST)).toHaveLength(0);
  });

  it("sends nothing on Enter in the Model field: only the button spends money", async () => {
    const { api } = renderApp(PAGE, withItems([stored]));
    await openTestDialog();

    const notPrevented = fireEvent.keyDown(field("Model"), { key: "Enter" });

    expect(notPrevented).toBe(false);
    expect(api.requestsTo(POST_TEST)).toHaveLength(0);
  });

  it("tests the default model and shows what happened", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => ({
          ok: true,
          model: "gpt-4o-mini",
          latency_ms: 1240,
          error: null,
          provider_status: 200,
        }),
      }),
    );
    const dialog = await openTestDialog();

    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    await within(dialog).findByText("The test call worked.");
    const body = api.requestsTo(POST_TEST)[0]?.body as components["schemas"]["CredentialTest"];
    expect(body.model).toBe("gpt-4o-mini");
    expect(body.through_worker).toBe(false);
    expect(body.max_tokens).toBe(16);
    expect(within(dialog).getByText("1.24 s")).toBeTruthy();
    expect(within(dialog).queryByRole("alert")).toBeNull();
  });

  it("shows a failed test with its reason and the provider's status, not as an API error", async () => {
    renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => ({
          ok: false,
          model: "gpt-4o-mini",
          latency_ms: 80,
          error: "the provider answered 401",
          provider_status: 401,
        }),
      }),
    );
    const dialog = await openTestDialog();

    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("The test call failed.");
    expect(alert.textContent).toContain("the provider answered 401");
    expect(alert.textContent).toContain("401");
    expect(alert.textContent).not.toContain("Request id");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("says when a failed test has no reason, rather than leaving a blank", async () => {
    renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => ({ ok: false, model: null, latency_ms: null, error: null }),
      }),
    );
    const dialog = await openTestDialog();

    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("gave no reason");
    expect(alert.textContent).toContain("-");
  });

  it("sends a model typed for this test, and asks for one when there is no default", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([credential({ default_model: null })], {
        [POST_TEST]: () =>
          new ApiFailure(
            400,
            "invalid_request",
            "is required: the credential has no default model",
            {
              details: { field: "model" },
            },
          ),
      }),
    );
    const dialog = await openTestDialog();
    expect(field("Model").required).toBe(true);
    expect(field("Model").value).toBe("");

    submitForm(dialog);

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("is required");
    expect(field("Model").getAttribute("aria-invalid")).toBe("true");
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  it("sends one call when pressed twice, and cannot be closed while it is on its way", async () => {
    let release: () => void = () => {};
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () =>
          new Promise<components["schemas"]["CredentialTestResult"]>((resolve) => {
            release = () => resolve({ ok: true, model: "gpt-4o-mini", latency_ms: 1 });
          }),
      }),
    );
    const dialog = await openTestDialog();
    const button = within(dialog).getByRole("button", { name: /spends money/ });

    fireEvent.click(button);
    await within(dialog).findByRole("button", { name: "Testing ..." });
    await within(dialog).findByText("Sending the test call ...");
    submitForm(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    const notPrevented = fireEvent(dialog, new Event("cancel", { cancelable: true }));

    expect(notPrevented).toBe(false);
    expect(screen.getByRole("dialog")).toBe(dialog);
    release();
    await within(dialog).findByText("The test call worked.");
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  it("leaves the model out when the default's field is cleared, so the default is used", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => ({ ok: true, model: "gpt-4o-mini", latency_ms: 1 }),
      }),
    );
    const dialog = await openTestDialog();
    type("Model", "");

    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    await within(dialog).findByText("The test call worked.");
    expect(api.requestsTo(POST_TEST)[0]?.body).toEqual({ through_worker: false, max_tokens: 16 });
  });

  it("takes the earlier result off the screen while a second test is on its way", async () => {
    type Result = components["schemas"]["CredentialTestResult"];
    let release: (result: Result) => void = () => {};
    let posts = 0;
    renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => {
          posts += 1;
          return posts === 1
            ? { ok: true, model: "gpt-4o-mini", latency_ms: 1 }
            : new Promise<Result>((resolve) => {
                release = resolve;
              });
        },
      }),
    );
    const dialog = await openTestDialog();
    const send = () => within(dialog).getByRole("button", { name: /spends money/ });
    fireEvent.click(send());
    await within(dialog).findByText("The test call worked.");

    fireEvent.click(send());

    await within(dialog).findByText("Sending the test call ...");
    expect(within(dialog).queryByText("The test call worked.")).toBeNull();
    release({ ok: true, model: "gpt-4o-mini", latency_ms: 1 });
    await within(dialog).findByText("The test call worked.");
  });

  const sendRefused = async (status: number, code: string, message: string) => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], { [POST_TEST]: () => new ApiFailure(status, code, message) }),
    );
    const dialog = await openTestDialog();
    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
    return { api, alert: await within(dialog).findByRole("alert") };
  };

  it("says a stored key cannot be used after a 422, and offers no retry", async () => {
    const { api, alert } = await sendRefused(422, "unprocessable", UNDECRYPTABLE_MESSAGE);

    expect(alert.textContent).toContain("The stored credential cannot be used");
    expect(alert.textContent).toContain("store its api_key again");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  it("says an operator must set the master key after a 503, and offers no retry", async () => {
    const { api, alert } = await sendRefused(503, "unavailable", MASTER_KEY_MESSAGE);

    expect(alert.textContent).toContain("An operator is needed");
    expect(alert.textContent).toContain("ORRERY_MASTER_KEY");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  it("offers Try again after a 429 and does not send again by itself", async () => {
    const { api } = renderApp(
      PAGE,
      withItems([stored], {
        [POST_TEST]: () => new ApiFailure(429, "rate_limited", "too many requests"),
      }),
    );
    const dialog = await openTestDialog();

    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    const alert = await within(dialog).findByRole("alert");
    expect(within(alert).getByRole("button", { name: "Try again" })).toBeTruthy();
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  describe("through a worker", () => {
    const fakeTimers = () =>
      vi.useFakeTimers({
        shouldAdvanceTime: true,
        toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
      });

    const openThroughWorker = async () => {
      const dialog = await openTestDialog();
      const toggle = within(dialog).getByRole("button", { name: "Through worker" });
      expect(toggle.getAttribute("aria-pressed")).toBe("false");
      fireEvent.click(toggle);
      expect(toggle.getAttribute("aria-pressed")).toBe("true");
      return dialog;
    };

    it("asks for a job and polls it every 2 s, showing attempts, until it is done", async () => {
      fakeTimers();
      let reads = 0;
      const { api } = renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () => {
            reads += 1;
            if (reads === 1) {
              return job({ status: "leased", attempts: 1 });
            }
            return job({
              status: "succeeded",
              attempts: 1,
              result: { ok: true, model: "gpt-4o-mini", latency_ms: 2100 },
              usage: { prompt_tokens: 12, completion_tokens: 3, llm_calls: 1 },
            });
          },
        }),
      );
      const dialog = await openThroughWorker();

      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

      await within(dialog).findByText(/Queued. A worker must be running/);
      expect(within(dialog).getByText("0 of 3")).toBeTruthy();
      const body = api.requestsTo(POST_TEST)[0]?.body as components["schemas"]["CredentialTest"];
      expect(body.through_worker).toBe(true);

      await act(() => vi.advanceTimersByTimeAsync(2000));
      await within(dialog).findByText("A worker has this job.");
      expect(within(dialog).getByText("1 of 3")).toBeTruthy();

      await act(() => vi.advanceTimersByTimeAsync(2000));
      await within(dialog).findByText("The test call worked, through a worker.");
      expect(within(dialog).getByText("2.10 s")).toBeTruthy();
      expect(within(dialog).getByText("12")).toBeTruthy();

      // Done: nothing polls any more.
      const finished = api.requestsTo("GET /jobs/{job_id}").length;
      await act(() => vi.advanceTimersByTimeAsync(10_000));
      expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(finished);
    });

    it("does not poll while the tab is hidden", async () => {
      fakeTimers();
      const { api } = renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () => job(),
        }),
      );
      const dialog = await openThroughWorker();
      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
      await within(dialog).findByText(/Queued. A worker must be running/);

      focusManager.setFocused(false);
      const before = api.requestsTo("GET /jobs/{job_id}").length;
      await act(() => vi.advanceTimersByTimeAsync(10_000));
      expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(before);
    });

    it("does not let a second test start while a job is waiting", async () => {
      fakeTimers();
      const { api } = renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () => job(),
        }),
      );
      const dialog = await openThroughWorker();
      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
      await within(dialog).findByText(/Queued. A worker must be running/);

      submitForm(dialog);
      // A second call would only reach the fake fetch on a later tick.
      await act(() => vi.advanceTimersByTimeAsync(0));

      expect(api.requestsTo(POST_TEST)).toHaveLength(1);
    });

    it("can be closed while a job waits, and polling stops", async () => {
      fakeTimers();
      const { api } = renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () => job(),
        }),
      );
      const dialog = await openThroughWorker();
      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
      await within(dialog).findByText(/Queued. A worker must be running/);

      fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

      const before = api.requestsTo("GET /jobs/{job_id}").length;
      await act(() => vi.advanceTimersByTimeAsync(10_000));
      expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(before);
    });

    it("shows last_error in accent when the job failed, and its attempts", async () => {
      renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () =>
            job({ status: "failed", attempts: 3, last_error: "the provider answered 401" }),
        }),
      );
      const dialog = await openThroughWorker();

      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

      const alert = await within(dialog).findByRole("alert");
      expect(alert.textContent).toContain("The test failed.");
      expect(alert.textContent).toContain("the provider answered 401");
      expect(alert.textContent).toContain("3 of 3");
      expect(within(alert).getByText("the provider answered 401").className).toContain(
        "text-accent",
      );
    });

    it("takes an earlier job's result off the screen while another test is on its way", async () => {
      fakeTimers();
      let release: (started: Job) => void = () => {};
      let posts = 0;
      renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => {
            posts += 1;
            return posts === 1
              ? job()
              : new Promise<Job>((resolve) => {
                  release = resolve;
                });
          },
          "GET /jobs/{job_id}": () =>
            job({ status: "succeeded", attempts: 1, result: { ok: true } }),
        }),
      );
      const dialog = await openThroughWorker();
      const send = () => within(dialog).getByRole("button", { name: /spends money/ });
      fireEvent.click(send());
      await within(dialog).findByText(/Queued. A worker must be running/);
      await act(() => vi.advanceTimersByTimeAsync(2000));
      await within(dialog).findByText("The test call worked, through a worker.");

      fireEvent.click(send());

      await within(dialog).findByText("Sending the test call ...");
      expect(within(dialog).queryByText("The test call worked, through a worker.")).toBeNull();
      release(job({ id: OTHER_ID }));
      await within(dialog).findByText(/Queued. A worker must be running/);
    });

    it("says the test failed when a job succeeded with a check that did not", async () => {
      fakeTimers();
      renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () =>
            job({ status: "succeeded", attempts: 1, result: { ok: false } }),
        }),
      );
      const dialog = await openThroughWorker();
      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
      await within(dialog).findByText(/Queued. A worker must be running/);

      await act(() => vi.advanceTimersByTimeAsync(2000));

      const alert = await within(dialog).findByRole("alert");
      expect(alert.textContent).toContain("The test failed.");
      expect(within(dialog).queryByText(/The test call worked/)).toBeNull();
    });

    it("says a cancelled job was cancelled, as a fact", async () => {
      renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job({ status: "cancelled", attempts: 1 }),
        }),
      );
      const dialog = await openThroughWorker();

      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

      await within(dialog).findByText("The job was cancelled.");
      expect(within(dialog).queryByRole("alert")).toBeNull();
    });

    it("keeps the last state when a read fails, and goes on after Try again", async () => {
      fakeTimers();
      let reads = 0;
      renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job(),
          "GET /jobs/{job_id}": () => {
            reads += 1;
            return reads === 1
              ? new ApiFailure(500, "internal", "storage failed")
              : job({ status: "succeeded", attempts: 1, result: { ok: true } });
          },
        }),
      );
      const dialog = await openThroughWorker();
      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));
      await within(dialog).findByText(/Queued. A worker must be running/);

      await act(() => vi.advanceTimersByTimeAsync(2000));

      await within(dialog).findByText("What is shown may be out of date.");
      expect(within(dialog).getByText(/Queued. A worker must be running/)).toBeTruthy();
      // A read that gave up stops the polling until Try again: section 4.6.
      await act(() => vi.advanceTimersByTimeAsync(4100));
      expect(reads).toBe(1);

      const retry = within(dialog).getByRole("button", { name: "Try again" });
      retry.focus();
      fireEvent.click(retry);

      expect(document.activeElement).toBe(dialog.querySelector('button[type="submit"]'));
      await within(dialog).findByText("The test call worked, through a worker.");
    });

    it("reads the list again when the job has finished, for its last use", async () => {
      const { api } = renderApp(
        PAGE,
        withItems([stored], {
          [POST_TEST]: () => job({ status: "succeeded", attempts: 1, result: { ok: true } }),
        }),
      );
      const dialog = await openThroughWorker();
      const before = api.requestsTo("GET /provider-credentials").length;

      fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

      await within(dialog).findByText("The test call worked, through a worker.");
      await waitFor(() =>
        expect(api.requestsTo("GET /provider-credentials").length).toBeGreaterThan(before),
      );
    });
  });
});

describe("deleting a credential", () => {
  const items = [credential()];
  const DELETE = "DELETE /provider-credentials/{credential_id}" as const;

  it("asks first, and a Cancel does nothing", async () => {
    const { api } = renderApp(PAGE, withItems(items));

    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });
    expect(dialog.textContent).toContain("openrouter");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo(DELETE)).toHaveLength(0);
  });

  it("deletes after confirming, says so, and puts focus on New credential", async () => {
    let removed = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => ({ items: removed ? [] : items }),
        [DELETE]: () => {
          removed = true;
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });
    const confirm = within(dialog).getByRole("button", { name: "Delete credential" });
    confirm.focus();

    fireEvent.click(confirm);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo(DELETE)[0]?.path).toBe(`/provider-credentials/${ID}`);
    await screen.findByText("Credential openrouter deleted.");
    await screen.findByText("No provider credentials yet");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "New credential" }));
  });

  it("links the running experiments the 409 names", async () => {
    const ids = ["00000000-0000-4000-8000-00000000f101", "00000000-0000-4000-8000-00000000f102"];
    const { api } = renderApp(
      PAGE,
      withItems(items, {
        [DELETE]: () =>
          new ApiFailure(409, "conflict", "still used", { details: { experiment_ids: ids } }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete credential" }));

    await within(dialog).findByRole("alert");
    for (const id of ids) {
      const link = within(dialog).getByRole("link", { name: id });
      expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/experiments/${id}`);
    }
    expect(api.requestsTo(DELETE)).toHaveLength(1);
  });

  it("does not list experiments for a 409 that names none", async () => {
    renderApp(
      PAGE,
      withItems(items, {
        [DELETE]: () => new ApiFailure(409, "conflict", "an evaluator uses this credential"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete credential" }));

    await within(dialog).findByRole("alert");
    expect(within(dialog).queryByRole("link")).toBeNull();
  });

  it("does not take a failure's details for a list of experiments", async () => {
    renderApp(
      PAGE,
      withItems(items, {
        [DELETE]: () =>
          new ApiFailure(500, "internal", "broken", { details: { experiment_ids: ["nope"] } }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete credential" }));

    await within(dialog).findByRole("alert");
    expect(within(dialog).queryByRole("link", { name: "nope" })).toBeNull();
  });

  it("says when the ten it lists may not be all of them", async () => {
    const ids = Array.from(
      { length: 10 },
      (_, index) => `00000000-0000-4000-8000-00000000f1${String(index).padStart(2, "0")}`,
    );
    renderApp(
      PAGE,
      withItems(items, {
        [DELETE]: () =>
          new ApiFailure(409, "conflict", "still used", { details: { experiment_ids: ids } }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete credential" }));

    expect(
      await within(dialog).findByText("The first ten of the running experiments that use it:"),
    ).toBeTruthy();
  });

  it("says a live evaluator or running experiment uses it, and offers no retry", async () => {
    const { api } = renderApp(
      PAGE,
      withItems(items, {
        [DELETE]: () => new ApiFailure(409, "conflict", "an evaluator uses this credential"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });
    const reads = api.requestsTo("GET /provider-credentials").length;

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete credential" }));

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("A live evaluator or running experiment uses");
    expect(alert.textContent).toContain("an evaluator uses this credential");
    expect(alert.textContent).toContain("req-test");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
    expect(screen.getByRole("dialog")).toBe(dialog);
    await waitFor(() =>
      expect(api.requestsTo("GET /provider-credentials").length).toBeGreaterThan(reads),
    );
  });

  it("forgets a failure for the next credential", async () => {
    const other = credential({ id: OTHER_ID, name: "other" });
    renderApp(
      PAGE,
      withItems([credential(), other], {
        [DELETE]: () => new ApiFailure(500, "internal", "storage failed"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const first = await screen.findByRole("dialog", { name: "Delete this credential?" });
    fireEvent.click(within(first).getByRole("button", { name: "Delete credential" }));
    await within(first).findByRole("alert");
    fireEvent.click(within(first).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(await screen.findByRole("button", { name: "Delete other" }));
    const second = await screen.findByRole("dialog", { name: "Delete this credential?" });

    expect(within(second).queryByRole("alert")).toBeNull();
  });
});

describe("Try again, which goes away once it is pressed", () => {
  const POST_TEST = "POST /provider-credentials/{credential_id}/test" as const;
  const DELETE = "DELETE /provider-credentials/{credential_id}" as const;
  const failed = () => new ApiFailure(500, "internal", "storage failed");

  const pressTryAgain = async (dialog: HTMLElement) => {
    const retry = await within(dialog).findByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
  };

  it("hands focus to Save in the form", async () => {
    renderApp(PAGE, withItems([], { "POST /provider-credentials": failed }));
    const dialog = await openNew();
    fillRequired();
    submitForm(dialog);

    await pressTryAgain(dialog);

    expect(document.activeElement).toBe(dialog.querySelector('button[type="submit"]'));
  });

  it("hands focus to the button that sends the test", async () => {
    renderApp(PAGE, withItems([credential()], { [POST_TEST]: failed }));
    const dialog = await openTestDialog();
    fireEvent.click(within(dialog).getByRole("button", { name: /spends money/ }));

    await pressTryAgain(dialog);

    expect(document.activeElement).toBe(dialog.querySelector('button[type="submit"]'));
  });

  it("hands focus to the button that confirms the delete", async () => {
    renderApp(PAGE, withItems([credential()], { [DELETE]: failed }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete openrouter" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this credential?" });
    const confirm = within(dialog).getByRole("button", { name: "Delete credential" });
    fireEvent.click(confirm);

    await pressTryAgain(dialog);

    expect(document.activeElement).toBe(confirm);
  });
});

describe("the five states of provider credentials", () => {
  it("loading: the frame and the way to add one stay while the list is read", async () => {
    let release: (value: { items: Credential[] }) => void = () => {};
    renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () =>
          new Promise<{ items: Credential[] }>((resolve) => {
            release = resolve;
          }),
      }),
    );

    await screen.findByRole("heading", { name: "Provider credentials", level: 1 });
    await screen.findByText("Loading ...");
    expect(screen.getByRole("button", { name: "New credential" })).toBeTruthy();

    await act(async () => {
      release({ items: [credential()] });
      await Promise.resolve();
    });
    await table();
  });

  it("empty: explains that evaluators and the experiment runner need one", async () => {
    renderApp(PAGE, withItems([]));

    await screen.findByText("No provider credentials yet");
    expect(screen.getByText(/Evaluators and the experiment runner need one/)).toBeTruthy();
  });

  it("error: shows the failure with its request id and offers Try again", async () => {
    let answers = 0;
    renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => {
          answers += 1;
          return answers === 1 ? new ApiFailure(500, "internal", "storage failed") : { items: [] };
        },
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("storage failed");
    expect(alert.textContent).toContain("req-test");

    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    await screen.findByText("No provider credentials yet");
  });

  it("error: an operator failure offers no retry", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => new ApiFailure(503, "unavailable", MASTER_KEY_MESSAGE),
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("An operator is needed");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("error: rows stay on screen when a later read fails", async () => {
    let answers = 0;
    const { queryClient } = renderApp(
      PAGE,
      routes({
        "GET /provider-credentials": () => {
          answers += 1;
          return answers === 1
            ? { items: [credential()] }
            : new ApiFailure(500, "internal", "storage failed");
        },
      }),
    );
    const list = await table();

    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: [WORKSPACE_ID, "provider-credentials"] });
    });

    await screen.findByText("What is shown may be out of date.");
    expect(within(list).getByText("openrouter")).toBeTruthy();
  });

  it("running spans: nothing polls this page while no test runs", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const { api } = renderApp(PAGE, withItems([credential()]));
    await table();
    const before = api.requests.length;

    await act(() => vi.advanceTimersByTimeAsync(60_000));

    expect(api.requests).toHaveLength(before);
  });

  it("large data: a long list keeps only the rows in view", async () => {
    const many = Array.from({ length: 2000 }, (_, index) =>
      credential({
        id: `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`,
        name: `c${index}`,
      }),
    );
    renderApp(PAGE, withItems(many));

    const list = await table();

    expect(within(list).getAllByRole("row").length).toBeLessThan(40);
    expect(list.getAttribute("aria-rowcount")).toBe("2001");
  });
});
