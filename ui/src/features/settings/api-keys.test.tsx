import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey, storeApiKey, storedApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type ApiKey = components["schemas"]["ApiKey"];
type ApiKeyCreate = components["schemas"]["ApiKeyCreate"];

const KEYS = `/w/${WORKSPACE_ID}/settings/api-keys`;
const SECRET = "orr_abcdefghijkl_S3cretPart";

function apiKey(fields: Partial<ApiKey> = {}): ApiKey {
  return {
    id: "00000000-0000-4000-8000-000000000101",
    name: "ci",
    prefix: "orr_abcdefghijkl",
    created_at: "2026-11-01T00:00:00.000000Z",
    last_used_at: null,
    expires_at: null,
    revoked_at: null,
    role: "member",
    ...fields,
  };
}

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  ...extra,
});

const withKeys = (items: ApiKey[], extra: FakeRoutes = {}) =>
  routes({ "GET /api-keys": () => ({ items }), ...extra });

const created = (fields: Partial<ApiKey> = {}) => ({ ...apiKey(fields), key: SECRET });

const nameField = () => screen.findByLabelText("Key name");
const submitForm = async () => {
  fireEvent.submit((await nameField()).closest("form") as HTMLFormElement);
};
const table = (name: string) => screen.findByRole("table", { name });

const stubClipboard = (writeText: (text: string) => Promise<void>) =>
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText },
    configurable: true,
  });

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
  Reflect.deleteProperty(navigator, "clipboard");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the list of keys", () => {
  it("shows name, prefix, created, last used and expiry", async () => {
    const used = new Date(Date.now() - 3 * 3_600_000).toISOString();
    renderApp(
      KEYS,
      withKeys([
        apiKey({ last_used_at: used, expires_at: "2099-03-04T23:59:59.000000Z" }),
        apiKey({
          id: "00000000-0000-4000-8000-000000000102",
          name: "old",
          prefix: "orr_bbbbbbbbbbbb",
        }),
      ]),
    );

    const list = await table("API keys");
    const row = within(list).getAllByRole("row")[1] as HTMLElement;
    const cells = within(row).getAllByRole("cell");
    expect(cells[0]?.textContent).toBe("ci");
    expect(cells[1]?.textContent).toBe("orr_abcdefghijkl");
    expect(cells[3]?.textContent).toBe("3 h ago");
    expect(cells[4]?.textContent).toBe("2099-03-04");
    expect(within(list).getAllByText("never")).toHaveLength(1);
  });

  it("says a key has expired, as a fact and not an error", async () => {
    renderApp(KEYS, withKeys([apiKey({ expires_at: "2025-01-02T23:59:59.000000Z" })]));

    const list = await table("API keys");

    expect(within(list).getByText("expired 2025-01-02")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("sets revoked keys apart, with no way to revoke them again", async () => {
    renderApp(
      KEYS,
      withKeys([
        apiKey(),
        apiKey({
          id: "00000000-0000-4000-8000-000000000102",
          name: "gone",
          revoked_at: "2026-11-05T00:00:00.000000Z",
        }),
      ]),
    );

    const revoked = await table("Revoked API keys");
    expect(within(revoked).getByText("gone")).toBeTruthy();
    expect(within(revoked).queryByRole("button")).toBeNull();
    const active = await table("API keys");
    expect(within(active).queryByText("gone")).toBeNull();
  });

  it("is wide enough for its grid, so a row covers its Revoke button", async () => {
    renderApp(
      KEYS,
      withKeys([
        apiKey(),
        apiKey({
          id: "00000000-0000-4000-8000-000000000102",
          name: "gone",
          revoked_at: "2026-11-05T00:00:00.000000Z",
        }),
      ]),
    );

    for (const list of [await table("API keys"), await table("Revoked API keys")]) {
      const floor = gridFloor(list.style.getPropertyValue("--table-grid"));
      expect(Number.parseInt(list.style.minWidth, 10)).toBeGreaterThanOrEqual(floor);
    }
  });

  it("says when every key is revoked", async () => {
    renderApp(KEYS, withKeys([apiKey({ revoked_at: "2026-11-05T00:00:00.000000Z" })]));

    await screen.findByText("No active keys");
    expect(await table("Revoked API keys")).toBeTruthy();
    expect(screen.queryByRole("table", { name: "API keys" })).toBeNull();
  });

  it("marks the key this browser uses, by its prefix", async () => {
    storeApiKey("orr_abcdefghijkl_rest");
    renderApp(
      KEYS,
      withKeys([
        apiKey(),
        apiKey({
          id: "00000000-0000-4000-8000-000000000102",
          name: "other",
          prefix: "orr_bbbbbbbbbbbb",
        }),
      ]),
    );

    const list = await table("API keys");
    const rows = within(list).getAllByRole("row");
    expect(rows[1]?.textContent).toContain("in use here");
    expect(rows[2]?.textContent).not.toContain("in use here");
    // The name gives way on a narrow table, so the word that matters stays readable.
    const word = within(rows[1] as HTMLElement).getByText("in use here");
    expect(word.className).toContain("flex-none");
    expect(word.previousElementSibling?.className).toContain("truncate");
  });
});

describe("the key in use is told apart", () => {
  it("does not take a stored key with a longer prefix for this one", async () => {
    storeApiKey("orr_abcdefghijklmn_rest");
    renderApp(KEYS, withKeys([apiKey()]));

    const list = await table("API keys");

    expect(within(list).queryByText("in use here")).toBeNull();
  });
});

describe("creating a key", () => {
  it("posts the name, and no expiry when none is given", async () => {
    const { api } = renderApp(KEYS, withKeys([], { "POST /api-keys": () => created() }));
    fireEvent.change(await nameField(), { target: { value: " ci-deploy " } });

    await submitForm();

    await screen.findByRole("dialog", { name: "Your new API key" });
    const body = api.requestsTo("POST /api-keys")[0]?.body as ApiKeyCreate;
    expect(body).toEqual({ name: "ci-deploy", role: "member" });
  });

  it("sends an expiry date as the end of that day in UTC", async () => {
    const { api } = renderApp(KEYS, withKeys([], { "POST /api-keys": () => created() }));
    fireEvent.change(await nameField(), { target: { value: "ci" } });
    fireEvent.change(screen.getByLabelText("Expires on (UTC, optional)"), {
      target: { value: "2030-05-06" },
    });

    await submitForm();

    await screen.findByRole("dialog");
    const body = api.requestsTo("POST /api-keys")[0]?.body as ApiKeyCreate;
    expect(body.expires_at).toBe("2030-05-06T23:59:59.000000Z");
  });

  it("marks the field a 400 names, and keeps the input", async () => {
    renderApp(
      KEYS,
      withKeys([], {
        "POST /api-keys": () =>
          new ApiFailure(400, "invalid_request", "must be in the future", {
            details: { field: "expires_at" },
          }),
      }),
    );
    const field = screen.findByLabelText("Expires on (UTC, optional)");
    fireEvent.change(await nameField(), { target: { value: "ci" } });
    fireEvent.change(await field, { target: { value: "2020-01-01" } });

    await submitForm();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("must be in the future");
    expect((await field).getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByText("req-test")).toBeTruthy();
    expect(((await nameField()) as HTMLInputElement).value).toBe("ci");
  });

  it("never retries a failed create, and offers Try again", async () => {
    let answers = 0;
    const { api } = renderApp(
      KEYS,
      withKeys([], {
        "POST /api-keys": () => {
          answers += 1;
          return answers === 1 ? new ApiFailure(500, "internal", "storage failed") : created();
        },
      }),
    );
    fireEvent.change(await nameField(), { target: { value: "ci" } });

    await submitForm();
    const retry = await screen.findByRole("button", { name: "Try again" });
    expect(api.requestsTo("POST /api-keys")).toHaveLength(1);
    retry.focus();

    fireEvent.click(retry);

    expect(document.activeElement).toBe(screen.getByRole("button", { name: /^Creat/ }));
    await screen.findByRole("dialog", { name: "Your new API key" });
    expect(api.requestsTo("POST /api-keys")).toHaveLength(2);
  });

  it("sends one request when submitted twice, so only one secret is made", async () => {
    let release: () => void = () => {};
    const { api } = renderApp(
      KEYS,
      withKeys([], {
        "POST /api-keys": () =>
          new Promise<ReturnType<typeof created>>((resolve) => {
            release = () => resolve(created());
          }),
      }),
    );
    fireEvent.change(await nameField(), { target: { value: "ci" } });

    await submitForm();
    await screen.findByRole("button", { name: "Creating ..." });
    await submitForm();
    release();

    await screen.findByRole("dialog", { name: "Your new API key" });
    expect(api.requestsTo("POST /api-keys")).toHaveLength(1);
  });

  it("offers today as the earliest date and no autofill of the name", async () => {
    renderApp(KEYS, withKeys([]));
    const field = await nameField();

    expect(field.getAttribute("autocomplete")).toBe("off");
    const date = screen.getByLabelText("Expires on (UTC, optional)");
    expect(date.getAttribute("min")).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  });

  it("lists the new key without its secret", async () => {
    const items: ApiKey[] = [];
    renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => ({ items }),
        "POST /api-keys": () => {
          items.push(apiKey({ name: "fresh" }));
          return created({ name: "fresh" });
        },
      }),
    );
    fireEvent.change(await nameField(), { target: { value: "fresh" } });
    await submitForm();
    await screen.findByRole("dialog");

    const list = await table("API keys");

    expect(within(list).getByText("fresh")).toBeTruthy();
    expect(list.textContent).not.toContain(SECRET);
  });

  it("clears the form once the key exists", async () => {
    renderApp(KEYS, withKeys([], { "POST /api-keys": () => created() }));
    const field = (await nameField()) as HTMLInputElement;
    fireEvent.change(field, { target: { value: "ci" } });

    await submitForm();
    await screen.findByRole("dialog");

    expect(field.value).toBe("");
  });
});

describe("the key shown once", () => {
  const opened = async () => {
    const app = renderApp(KEYS, withKeys([], { "POST /api-keys": () => created() }));
    fireEvent.change(await nameField(), { target: { value: "ci" } });
    await submitForm();
    await screen.findByRole("dialog", { name: "Your new API key" });
    return app;
  };

  it("shows the key once, read-only, with a plain warning", async () => {
    await opened();

    const box = screen.getByLabelText("API key ci") as HTMLTextAreaElement;
    expect(box.value).toBe(SECRET);
    expect(box.readOnly).toBe(true);
    expect(box.getAttribute("autocomplete")).toBe("off");
    expect(screen.getByText(/only time this key is shown/)).toBeTruthy();
  });

  it("describes the dialog with the warning, for a screen reader", async () => {
    await opened();

    const describedBy = screen.getByRole("dialog").getAttribute("aria-describedby");
    expect(document.getElementById(describedBy as string)?.textContent).toMatch(
      /only time this key is shown/,
    );
  });

  it("copies the key and says so", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>(() => Promise.resolve());
    stubClipboard(writeText);
    await opened();

    fireEvent.click(screen.getByRole("button", { name: "Copy" }));

    await screen.findByText("Copied.");
    expect(writeText).toHaveBeenCalledWith(SECRET);
  });

  it("says when copying is not available, and the key stays selectable", async () => {
    stubClipboard(() => Promise.reject(new Error("denied")));
    await opened();

    fireEvent.click(screen.getByRole("button", { name: "Copy" }));

    await screen.findByText(/Copying is not available here/);
    expect((screen.getByLabelText("API key ci") as HTMLTextAreaElement).value).toBe(SECRET);
  });

  it("keeps the secret out of both query caches, the URL and storage", async () => {
    const { queryClient, router } = await opened();

    const dump = JSON.stringify([
      queryClient
        .getQueryCache()
        .getAll()
        .map((query) => query.state),
      queryClient
        .getMutationCache()
        .getAll()
        .map((mutation) => mutation.state),
    ]);
    expect(dump).not.toContain(SECRET);
    expect(dump).not.toContain("S3cretPart");
    expect(router.state.location.href).not.toContain("S3cretPart");
    const stored = JSON.stringify({ ...window.localStorage, ...window.sessionStorage });
    expect(stored).not.toContain("S3cretPart");
  });

  it("is gone from the page once Done is pressed, and focus returns to the name", async () => {
    await opened();
    (screen.getByRole("button", { name: "Done" }) as HTMLElement).focus();

    fireEvent.click(screen.getByRole("button", { name: "Done" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.body.innerHTML).not.toContain("S3cretPart");
    expect(document.activeElement).toBe(await nameField());
  });

  it("is gone as well when the browser closes the dialog, as Escape does", async () => {
    await opened();

    act(() => (screen.getByRole("dialog") as HTMLDialogElement).close());

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.body.innerHTML).not.toContain("S3cretPart");
  });
});

describe("revoking a key", () => {
  const items = [apiKey()];

  it("asks first, and a Cancel does nothing", async () => {
    const { api } = renderApp(
      KEYS,
      withKeys(items, { "DELETE /api-keys/{api_key_id}": () => undefined }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });
    expect(dialog.textContent).toContain("orr_abcdefghijkl");
    expect(dialog.textContent).not.toContain("signed in with");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("DELETE /api-keys/{api_key_id}")).toHaveLength(0);
  });

  it("leaves the Revoke button in place while it asks, for focus to come back to", async () => {
    renderApp(KEYS, withKeys(items));
    const opener = await screen.findByRole("button", { name: "Revoke ci" });
    opener.focus();

    fireEvent.click(opener);
    const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });

    expect(opener.isConnected).toBe(true);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(opener);
  });

  it("revokes after confirming, moves the key apart and keeps the focus on the page", async () => {
    let revoked = false;
    const { api } = renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => ({
          items: [apiKey(revoked ? { revoked_at: "2026-11-07T12:00:00.000000Z" } : {})],
        }),
        "DELETE /api-keys/{api_key_id}": () => {
          revoked = true;
          return undefined;
        },
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });
    (within(dialog).getByRole("button", { name: "Revoke key" }) as HTMLElement).focus();
    fireEvent.click(within(dialog).getByRole("button", { name: "Revoke key" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.requestsTo("DELETE /api-keys/{api_key_id}")[0]?.path).toBe(
      `/api-keys/${apiKey().id}`,
    );
    expect(document.activeElement).toBe(await nameField());
    expect(await table("Revoked API keys")).toBeTruthy();
    expect(screen.queryByRole("table", { name: "API keys" })).toBeNull();
  });

  it("does not send a later Cancel's focus to the name field after an earlier revoke", async () => {
    let revoked = false;
    const other = apiKey({
      id: "00000000-0000-4000-8000-000000000102",
      name: "other",
      prefix: "orr_bbbbbbbbbbbb",
    });
    renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => ({
          items: [apiKey(revoked ? { revoked_at: "2026-11-07T12:00:00.000000Z" } : {}), other],
        }),
        "DELETE /api-keys/{api_key_id}": () => {
          revoked = true;
          return undefined;
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const first = await screen.findByRole("dialog", { name: "Revoke this key?" });
    fireEvent.click(within(first).getByRole("button", { name: "Revoke key" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    const opener = await screen.findByRole("button", { name: "Revoke other" });
    opener.focus();
    fireEvent.click(opener);
    const second = await screen.findByRole("dialog", { name: "Revoke this key?" });
    // Inside the dialog, as in a browser: React puts back focus held outside a commit.
    const cancel = within(second).getByRole("button", { name: "Cancel" });
    cancel.focus();
    fireEvent.click(cancel);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).not.toBe(await nameField());
  });

  it("cannot be cancelled while the revoke is on its way, and shows how it ended", async () => {
    let finish: (value: ApiFailure) => void = () => {};
    renderApp(
      KEYS,
      withKeys(items, {
        "DELETE /api-keys/{api_key_id}": () =>
          new Promise<ApiFailure>((resolve) => {
            finish = resolve;
          }),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Revoke key" }));
    await within(dialog).findByRole("button", { name: "Revoking ..." });

    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

    expect(screen.getByRole("dialog")).toBe(dialog);
    finish(new ApiFailure(500, "internal", "storage failed"));
    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("storage failed");
  });

  it("reads the list again after a failed revoke, and forgets the failure for the next key", async () => {
    const other = apiKey({
      id: "00000000-0000-4000-8000-000000000102",
      name: "other",
      prefix: "orr_bbbbbbbbbbbb",
    });
    const { api } = renderApp(
      KEYS,
      withKeys([apiKey(), other], {
        "DELETE /api-keys/{api_key_id}": () => new ApiFailure(500, "internal", "storage failed"),
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const first = await screen.findByRole("dialog", { name: "Revoke this key?" });
    const reads = api.requestsTo("GET /api-keys").length;
    fireEvent.click(within(first).getByRole("button", { name: "Revoke key" }));

    await within(first).findByRole("alert");
    await waitFor(() => expect(api.requestsTo("GET /api-keys").length).toBeGreaterThan(reads));
    fireEvent.click(within(first).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(await screen.findByRole("button", { name: "Revoke other" }));
    const second = await screen.findByRole("dialog", { name: "Revoke this key?" });

    expect(within(second).queryByRole("alert")).toBeNull();
  });

  it("stays open when revoking fails, with the reason", async () => {
    renderApp(
      KEYS,
      withKeys(items, {
        "DELETE /api-keys/{api_key_id}": () => new ApiFailure(404, "not_found", "no such API key"),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
    const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Revoke key" }));

    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("Not found in this workspace");
    expect(alert.textContent).toContain("no such API key");
    expect(alert.textContent).toContain("req-test");
    expect(screen.getByRole("dialog")).toBe(dialog);
  });

  describe("the key in use", () => {
    const inUse = "orr_abcdefghijkl_rest";

    it("is warned about before it is revoked", async () => {
      storeApiKey(inUse);
      renderApp(KEYS, withKeys(items));

      fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
      const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });

      expect(dialog.textContent).toContain("the key this browser is signed in with");
      expect(dialog.textContent).toContain("signs you out");
      const describedBy = dialog.getAttribute("aria-describedby");
      expect(document.getElementById(describedBy as string)?.textContent).toContain(
        "the key this browser is signed in with",
      );
    });

    it("sends the next request to sign-in, which forgets the key", async () => {
      storeApiKey(inUse);
      let revoked = false;
      const { router } = renderApp(
        KEYS,
        routes({
          "GET /workspaces": (request) =>
            request.headers.has("x-api-key")
              ? { items: [workspace()] }
              : new ApiFailure(401, "unauthorized", "an API key is required"),
          "GET /api-keys": () =>
            revoked ? new ApiFailure(401, "unauthorized", "revoked") : { items: [apiKey()] },
          "DELETE /api-keys/{api_key_id}": () => {
            revoked = true;
            return undefined;
          },
        }),
      );

      fireEvent.click(await screen.findByRole("button", { name: "Revoke ci" }));
      const dialog = await screen.findByRole("dialog", { name: "Revoke this key?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Revoke key" }));

      await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
      expect(storedApiKey()).toBeNull();
    });
  });
});

describe("the five states of API keys", () => {
  it("loading: the frame stays while the list is read", async () => {
    let release: (value: { items: ApiKey[] }) => void = () => {};
    renderApp(
      KEYS,
      routes({
        "GET /api-keys": () =>
          new Promise<{ items: ApiKey[] }>((resolve) => {
            release = resolve;
          }),
      }),
    );

    await screen.findByRole("heading", { name: "API keys", level: 1 });
    await screen.findByText("Loading ...");
    expect(screen.getByLabelText("Key name")).toBeTruthy();

    await act(async () => {
      release({ items: [apiKey()] });
      await Promise.resolve();
    });
    await table("API keys");
  });

  it("empty: says none are needed locally and what SDKs need", async () => {
    renderApp(KEYS, withKeys([]));

    await screen.findByText("No API keys yet");
    expect(screen.getByText(/In local mode none are needed to use the UI/)).toBeTruthy();
  });

  it("error: shows the failure with its request id and offers Try again", async () => {
    let answers = 0;
    renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => {
          answers += 1;
          return answers === 1 ? new ApiFailure(500, "internal", "storage failed") : { items: [] };
        },
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("storage failed");
    expect(alert.textContent).toContain("req-test");

    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    await screen.findByText("No API keys yet");
  });

  it("error: an operator failure offers no retry", async () => {
    renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => new ApiFailure(503, "unavailable", "the store is not configured"),
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("An operator is needed");
    expect(within(alert).queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("error: rows stay on screen when a later read fails", async () => {
    let answers = 0;
    const { queryClient } = renderApp(
      KEYS,
      routes({
        "GET /api-keys": () => {
          answers += 1;
          return answers === 1
            ? { items: [apiKey()] }
            : new ApiFailure(500, "internal", "storage failed");
        },
      }),
    );
    const list = await table("API keys");

    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: [WORKSPACE_ID, "api-keys"] });
    });

    await screen.findByText("What is shown may be out of date.");
    expect(within(list).getByText("ci")).toBeTruthy();
  });

  it("running spans: nothing polls this page", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const { api } = renderApp(KEYS, withKeys([apiKey()]));
    await table("API keys");
    const before = api.requests.length;

    await act(() => vi.advanceTimersByTimeAsync(60_000));

    expect(api.requests).toHaveLength(before);
  });

  it("large data: a long list keeps only the rows in view", async () => {
    const many = Array.from({ length: 2000 }, (_, index) =>
      apiKey({
        id: `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`,
        name: `k${index}`,
      }),
    );
    renderApp(KEYS, withKeys(many));

    const list = await table("API keys");

    expect(within(list).getAllByRole("row").length).toBeLessThan(40);
    expect(list.getAttribute("aria-rowcount")).toBe("2001");
  });
});
