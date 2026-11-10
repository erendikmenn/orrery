import type { OperationOf, PathOf, ResultOf } from "../api/client.ts";
import type { components } from "../api/schema.gen.ts";

/**
 * A fake fetch at the boundary of the app, typed by the contract: a reply that does
 * not match api/openapi.yaml does not compile.
 */

type Method = "get" | "post" | "put" | "patch" | "delete";
type ErrorBody = components["schemas"]["Error"];

export type FakeRequest = {
  method: string;
  path: string;
  query: URLSearchParams;
  headers: Headers;
  body: unknown;
  /** The body as sent, for what JSON.parse would change. */
  rawBody: string | undefined;
};

type Reply<Result> = Result | ApiFailure | RawBody | Promise<Result | ApiFailure | RawBody>;

type FailureOptions = {
  headers?: Record<string, string>;
  details?: NonNullable<ErrorBody["error"]["details"]>;
};

/** A body sent as given: JSON text with a number no JS value can hold, or bytes. */
export class RawBody {
  readonly body: BodyInit;
  readonly contentType: string | undefined;

  constructor(body: BodyInit, contentType?: string) {
    this.body = body;
    this.contentType = contentType;
  }
}

/** The name of the same reply in the quality screens' tests. */
export const RawReply = RawBody;

export class ApiFailure {
  readonly status: number;
  readonly code: string;
  readonly message: string;
  readonly options: FailureOptions;

  constructor(status: number, code: string, message: string, options: FailureOptions = {}) {
    this.status = status;
    this.code = code;
    this.message = message;
    this.options = options;
  }
}

type RoutesOf<M extends Method> = {
  [P in PathOf<M> as `${Uppercase<M>} ${P}`]?: (
    request: FakeRequest,
  ) => Reply<ResultOf<OperationOf<M, P>>>;
};

export type FakeRoutes = RoutesOf<"get"> &
  RoutesOf<"post"> &
  RoutesOf<"put"> &
  RoutesOf<"patch"> &
  RoutesOf<"delete">;

function matcher(template: string): RegExp {
  const pattern = template.replace(/\{\w+\}/g, "[^/]+");
  return new RegExp(`^${pattern}$`);
}

function respond(reply: unknown): Response {
  const headers = new Headers({
    "content-type": "application/json",
    "x-request-id": "req-test",
  });
  if (reply instanceof ApiFailure) {
    for (const [name, value] of Object.entries(reply.options.headers ?? {})) {
      headers.set(name, value);
    }
    const error: ErrorBody["error"] = {
      code: reply.code,
      message: reply.message,
      details: reply.options.details,
    };
    return new Response(JSON.stringify({ error }), { status: reply.status, headers });
  }
  if (reply instanceof RawBody) {
    if (reply.contentType !== undefined) {
      headers.set("content-type", reply.contentType);
    }
    return new Response(reply.body, { status: 200, headers });
  }
  if (reply === undefined) {
    return new Response(null, { status: 204, headers });
  }
  return new Response(JSON.stringify(reply), { status: 200, headers });
}

export type FakeApi = {
  fetch: typeof fetch;
  requests: FakeRequest[];
  /** The requests a route received, in order. */
  requestsTo: (route: keyof FakeRoutes) => FakeRequest[];
};

export function fakeApi(routes: FakeRoutes): FakeApi {
  const table = Object.entries(routes).map(([route, handler]) => {
    const [method = "", template = ""] = route.split(" ");
    return { route, method, pattern: matcher(template), handler };
  });
  const requests: (FakeRequest & { route: string })[] = [];

  const fakeFetch: typeof fetch = async (input, init) => {
    const url = new URL(String(input), "http://orrery.test");
    const path = url.pathname.replace(/^\/api\/v1/, "");
    const method = init?.method ?? "GET";
    const entry = table.find((row) => row.method === method && row.pattern.test(path));
    if (!entry) {
      throw new Error(`no fake route for ${method} ${path}`);
    }
    const request: FakeRequest = {
      method,
      path,
      query: url.searchParams,
      headers: new Headers(init?.headers),
      body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined,
      rawBody: typeof init?.body === "string" ? init.body : undefined,
    };
    requests.push({ ...request, route: entry.route });
    const handler = entry.handler as (request: FakeRequest) => unknown;
    return respond(await handler(request));
  };

  return {
    fetch: fakeFetch,
    requests,
    requestsTo: (route) => requests.filter((request) => request.route === route),
  };
}
