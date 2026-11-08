import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiFailure, RawBody, fakeApi } from "../test/fake-api.ts";
import { clearApiKey, storeApiKey, storedApiKey } from "./auth.ts";
import { inWorkspace, unscoped } from "./client.ts";
import { ApiError, describeError } from "./errors.ts";
import { createQueryClient, retryDelayMs, shouldRetry, workspaceKey } from "./query-client.ts";

const WORKSPACE = "00000000-0000-4000-8000-000000000001";

const workspace = {
  id: WORKSPACE,
  organization_id: "00000000-0000-4000-8000-000000000002",
  name: "Acme Support",
  created_at: "2026-11-01T00:00:00.000000Z",
};

function useApi(routes: Parameters<typeof fakeApi>[0]) {
  const api = fakeApi(routes);
  vi.stubGlobal("fetch", api.fetch);
  return api;
}

async function failure(call: Promise<unknown>): Promise<ApiError> {
  const error: unknown = await call.then(
    () => new Error("expected a failure"),
    (reason: unknown) => reason,
  );
  if (error instanceof ApiError) {
    return error;
  }
  throw error;
}

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the client", () => {
  it("reads a body as text, keeping a number no JS value can hold", async () => {
    useApi({
      "GET /runs/{run_id}/payloads/{field}": () => new RawBody("12345678901234567890"),
    });

    const text = await inWorkspace(WORKSPACE).getText("/runs/{run_id}/payloads/{field}", {
      path: { run_id: "r", field: "inputs" },
      query: {},
    });

    expect(text).toBe("12345678901234567890");
  });

  it("reads an attachment as bytes and asks for any type", async () => {
    const api = useApi({
      "GET /runs/{run_id}/attachments/{name}": () => new RawBody("bytes"),
    });

    const blob = await inWorkspace(WORKSPACE).getBlob("/runs/{run_id}/attachments/{name}", {
      path: { run_id: "r", name: "a b.txt" },
      query: {},
    });

    expect(await blob.text()).toBe("bytes");
    expect(api.requestsTo("GET /runs/{run_id}/attachments/{name}")[0]?.path).toBe(
      "/runs/r/attachments/a%20b.txt",
    );
    expect(api.requests[0]?.headers.get("accept")).toBe("*/*");
  });

  it("calls /api/v1 and returns the parsed body", async () => {
    const api = useApi({ "GET /workspaces": () => ({ items: [workspace] }) });

    const page = await unscoped().get("/workspaces");

    expect(page.items[0]?.name).toBe("Acme Support");
    expect(api.requests).toHaveLength(1);
    expect(api.requests[0]?.headers.has("x-workspace-id")).toBe(false);
  });

  it("sends the workspace on scoped operations", async () => {
    const api = useApi({ "GET /projects": () => ({ items: [], next_cursor: null }) });

    await inWorkspace(WORKSPACE).get("/projects", { query: { kind: "tracing", limit: 10 } });

    const request = api.requestsTo("GET /projects")[0];
    expect(request?.headers.get("x-workspace-id")).toBe(WORKSPACE);
    expect(request?.query.get("kind")).toBe("tracing");
    expect(request?.query.get("limit")).toBe("10");
  });

  it("hands the abort signal to fetch", async () => {
    const api = useApi({ "GET /projects": () => ({ items: [], next_cursor: null }) });
    const sent = vi.fn<typeof fetch>(api.fetch);
    vi.stubGlobal("fetch", sent);
    const { signal } = new AbortController();

    await inWorkspace(WORKSPACE).get("/projects", { signal });

    expect(sent.mock.calls[0]?.[1]?.signal).toBe(signal);
  });

  it("repeats an array parameter, which is how the server reads it", async () => {
    const api = useApi({ "GET /jobs": () => ({ items: [], next_cursor: null }) });

    await inWorkspace(WORKSPACE).get("/jobs", { query: { status: ["queued", "failed"] } });

    expect(api.requestsTo("GET /jobs")[0]?.query.getAll("status")).toEqual(["queued", "failed"]);
  });

  it("leaves out query parameters without a value", async () => {
    const api = useApi({ "GET /projects": () => ({ items: [], next_cursor: null }) });

    await inWorkspace(WORKSPACE).get("/projects", { query: { name_contains: undefined } });

    expect(api.requestsTo("GET /projects")[0]?.query.has("name_contains")).toBe(false);
  });

  it("percent-encodes free text in a path", async () => {
    const seen: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn<(input: string) => Promise<Response>>(async (input) => {
        seen.push(input);
        return new Response(null, { status: 204 });
      }),
    );

    await inWorkspace(WORKSPACE).delete("/datasets/{dataset_id}/tags/{tag}", {
      path: { dataset_id: "d", tag: "a/b c" },
    });

    expect(seen).toEqual(["/api/v1/datasets/d/tags/a%2Fb%20c"]);
  });

  it("sends a JSON body, and merge patch where the contract declares it", async () => {
    const project = {
      id: "p",
      workspace_id: WORKSPACE,
      name: "n",
      kind: "tracing" as const,
      metadata: {},
      start_time: "2026-11-01T00:00:00Z",
      created_at: "2026-11-01T00:00:00Z",
      updated_at: "2026-11-01T00:00:00Z",
    };
    const api = useApi({
      "POST /projects": () => project,
      "PATCH /projects/{project_id}": () => project,
    });
    const client = inWorkspace(WORKSPACE);

    await client.post("/projects", { body: { name: "n" } });
    await client.patch("/projects/{project_id}", {
      path: { project_id: "p" },
      body: { description: null },
      contentType: "application/merge-patch+json",
    });

    const [created, patched] = api.requests;
    expect(created?.headers.get("content-type")).toBe("application/json");
    expect(created?.body).toEqual({ name: "n" });
    expect(patched?.headers.get("content-type")).toBe("application/merge-patch+json");
    expect(patched?.body).toEqual({ description: null });
  });

  it("returns undefined for a 204", async () => {
    useApi({ "DELETE /projects/{project_id}": () => undefined });

    const result = await inWorkspace(WORKSPACE).delete("/projects/{project_id}", {
      path: { project_id: "p" },
    });

    expect(result).toBeUndefined();
  });
});

describe("authentication", () => {
  it("sends no key in keyless local mode", async () => {
    const api = useApi({ "GET /workspaces": () => ({ items: [] }) });

    await unscoped().get("/workspaces");

    expect(api.requests[0]?.headers.has("x-api-key")).toBe(false);
  });

  it("sends the stored key as x-api-key", async () => {
    storeApiKey("orr_test");
    const api = useApi({ "GET /workspaces": () => ({ items: [] }) });

    await unscoped().get("/workspaces");

    expect(api.requests[0]?.headers.get("x-api-key")).toBe("orr_test");
  });

  it("can check a key that is not stored yet", async () => {
    const api = useApi({ "GET /workspaces": () => ({ items: [] }) });

    await unscoped("orr_candidate").get("/workspaces");

    expect(api.requests[0]?.headers.get("x-api-key")).toBe("orr_candidate");
    expect(storedApiKey()).toBeNull();
  });

  it("keeps the key in sessionStorage and never in localStorage", () => {
    storeApiKey("orr_test");

    expect(window.sessionStorage.length).toBe(1);
    expect(window.localStorage.length).toBe(0);

    clearApiKey();
    expect(storedApiKey()).toBeNull();
    expect(window.sessionStorage.length).toBe(0);
  });

  it("keeps the key for this page when storage is blocked", () => {
    const blocked = () => {
      throw new Error("storage is blocked");
    };
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(blocked);
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(blocked);
    vi.spyOn(Storage.prototype, "removeItem").mockImplementation(blocked);

    storeApiKey("orr_test");
    expect(storedApiKey()).toBe("orr_test");

    clearApiKey();
    expect(storedApiKey()).toBeNull();
  });
});

describe("a failed call", () => {
  it("carries the code, message, details and request id", async () => {
    useApi({
      "POST /projects": () =>
        new ApiFailure(409, "name_taken", "the name is taken", {
          details: { field: "name" },
        }),
    });

    const error = await failure(inWorkspace(WORKSPACE).post("/projects", { body: { name: "n" } }));

    expect(error.status).toBe(409);
    expect(error.code).toBe("name_taken");
    expect(error.message).toBe("the name is taken");
    expect(error.field).toBe("name");
    expect(error.requestId).toBe("req-test");
  });

  it("reads Retry-After", async () => {
    useApi({
      "GET /workspaces": () =>
        new ApiFailure(503, "unavailable", "busy", { headers: { "retry-after": "7" } }),
    });

    expect((await failure(unscoped().get("/workspaces"))).retryAfterSeconds).toBe(7);
  });

  it("survives a body that is not the Error shape", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn<() => Promise<Response>>(
        async () => new Response("<html>bad gateway</html>", { status: 502 }),
      ),
    );

    const error = await failure(unscoped().get("/workspaces"));

    expect(error.status).toBe(502);
    expect(error.code).toBe("http_error");
  });

  it("reports no response as status 0", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn<() => Promise<Response>>(async () => {
        throw new TypeError("network down");
      }),
    );

    const error = await failure(unscoped().get("/workspaces"));

    expect(error.status).toBe(0);
    expect(describeError(error).title).toBe("No answer from orrery");
  });

  it("passes an aborted read through untouched", async () => {
    const abort = new AbortController();
    abort.abort();
    vi.stubGlobal(
      "fetch",
      vi.fn<() => Promise<Response>>(async () => {
        throw new DOMException("aborted", "AbortError");
      }),
    );

    const reason: unknown = await unscoped()
      .get("/workspaces", { signal: abort.signal })
      .catch((error: unknown) => error);

    expect(reason).toBeInstanceOf(DOMException);
  });
});

describe("describeError", () => {
  const display = (status: number, message = "m", retryAfter: number | null = null) =>
    describeError(new ApiError(status, "code", message, "req-1", null, retryAfter));

  it("always gives the request id", () => {
    expect(display(500).requestId).toBe("req-1");
  });

  it("tells an operator problem from a busy server", () => {
    expect(display(503, "m", 1).canRetry).toBe(true);
    expect(display(503).canRetry).toBe(false);
    expect(display(503).title).toBe("An operator is needed");
  });

  it("tells the two kinds of 403 apart", () => {
    expect(display(403, "request authority or origin is not allowed").title).toBe(
      "This address is not admitted",
    );
    expect(display(403, "the key may not act here").title).toBe("Not allowed");
  });

  it("explains 404, 413, 422 and 501", () => {
    expect(display(404).title).toBe("Not found in this workspace");
    expect(display(413).title).toBe("The request was too large");
    expect(display(422).canRetry).toBe(false);
    expect(display(501).title).toBe("This process does not serve the API");
  });

  it("offers retry for a server failure", () => {
    expect(display(500).canRetry).toBe(true);
  });

  it("does not show the text of an unknown failure", () => {
    const shown = describeError(new Error("secret detail"));
    expect(shown.message).not.toContain("secret detail");
  });
});

describe("the query client", () => {
  it("retries a read on 429 and on 503 with Retry-After, three times at most", () => {
    const busy = new ApiError(429, "overloaded", "m", null, null, 2);
    const unavailable = new ApiError(503, "unavailable", "m", null, null, 1);

    expect(shouldRetry(0, busy)).toBe(true);
    expect(shouldRetry(2, unavailable)).toBe(true);
    expect(shouldRetry(3, busy)).toBe(false);
  });

  it("does not retry what waiting cannot fix", () => {
    expect(shouldRetry(0, new ApiError(503, "unavailable", "m"))).toBe(false);
    expect(shouldRetry(0, new ApiError(400, "invalid", "m"))).toBe(false);
    expect(shouldRetry(0, new ApiError(500, "internal", "m"))).toBe(false);
    expect(shouldRetry(0, new Error("bug"))).toBe(false);
  });

  it("waits as long as the server says", () => {
    expect(retryDelayMs(0, new ApiError(429, "overloaded", "m", null, null, 4))).toBe(4000);
    expect(retryDelayMs(0, new ApiError(429, "overloaded", "m"))).toBe(1000);
  });

  it("never retries a mutation on its own", () => {
    const client = createQueryClient();
    expect(client.getDefaultOptions().mutations?.retry).toBe(false);
  });

  it("reports a 401 from a read and from a mutation", async () => {
    const onUnauthorized = vi.fn<() => void>();
    const client = createQueryClient({ onUnauthorized });
    const unauthorized = new ApiError(401, "unauthorized", "m");

    await client
      .fetchQuery({
        queryKey: ["a"],
        queryFn: () => Promise.reject(unauthorized),
      })
      .catch(() => undefined);
    await client
      .getMutationCache()
      .build(client, { mutationFn: () => Promise.reject(unauthorized) })
      .execute(undefined)
      .catch(() => undefined);

    expect(onUnauthorized).toHaveBeenCalledTimes(2);
  });

  it("starts keys with the workspace", () => {
    expect(workspaceKey(WORKSPACE, "projects", 1)).toEqual([WORKSPACE, "projects", 1]);
  });
});

describe("a browser that blocks storage", () => {
  const blockStorage = () =>
    vi.spyOn(window, "sessionStorage", "get").mockImplementation(() => {
      throw new Error("blocked");
    });

  afterEach(() => {
    vi.restoreAllMocks();
    clearApiKey();
  });

  it("keeps the key for as long as the page lasts", () => {
    blockStorage();

    storeApiKey("orr_key");

    expect(storedApiKey()).toBe("orr_key");
  });

  it("forgets it on sign-out as well", () => {
    blockStorage();
    storeApiKey("orr_key");

    clearApiKey();

    expect(storedApiKey()).toBeNull();
  });
});
