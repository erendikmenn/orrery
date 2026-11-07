import { authHeaders } from "./auth.ts";
import { apiErrorFrom, noResponseError } from "./errors.ts";
import type { paths } from "./schema.gen.ts";

const BASE = "/api/v1";

type Method = "get" | "post" | "put" | "patch" | "delete";

/** The paths that have an operation for `M`. */
export type PathOf<M extends Method> = {
  [P in keyof paths]: paths[P][M] extends { responses: unknown } ? P : never;
}[keyof paths];

export type OperationOf<M extends Method, P extends PathOf<M>> = paths[P][M];

type JsonContent<R> = R extends { content: { "application/json": infer Body } } ? Body : never;

/** What an operation returns on success. A 204 has no content, so it is undefined. */
export type ResultOf<Op> = Op extends { responses: infer R }
  ? JsonContent<R[Extract<keyof R, 200 | 201 | 202>]> | (204 extends keyof R ? undefined : never)
  : never;

type QueryOption<Op> = Op extends { parameters: { query: infer Q } }
  ? { query: Q }
  : Op extends { parameters: { query?: infer Q } }
    ? [Q] extends [undefined | never]
      ? { query?: never }
      : { query?: NonNullable<Q> }
    : { query?: never };

type PathOption<Op> = Op extends { parameters: { path: infer Params } }
  ? { path: Params }
  : { path?: never };

type BodyOption<Op> = Op extends { requestBody?: never }
  ? { body?: never }
  : Op extends { requestBody?: { content: { "application/json": infer Body } } }
    ? { body: Body; contentType?: "application/json" }
    : Op extends { requestBody?: { content: { "application/merge-patch+json": infer Body } } }
      ? { body: Body; contentType: "application/merge-patch+json" }
      : { body?: never };

export type RequestOptions<Op> = QueryOption<Op> &
  PathOption<Op> &
  BodyOption<Op> & { signal?: AbortSignal };

type LooseOptions = {
  query?: object;
  path?: object;
  body?: unknown;
  contentType?: string;
  signal?: AbortSignal;
};

/** Optional when an operation needs nothing, required when it needs something. */
type OptionsArg<Op> =
  object extends RequestOptions<Op>
    ? [options?: RequestOptions<Op>]
    : [options: RequestOptions<Op>];

function buildUrl(path: string, options: LooseOptions): string {
  const params = (options.path ?? {}) as Record<string, string | number>;
  const filled = path.replace(/\{(\w+)\}/g, (_, name: string) =>
    encodeURIComponent(String(params[name])),
  );
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(options.query ?? {})) {
    // The contract's arrays are repeated parameters, its default form style.
    for (const item of Array.isArray(value) ? value : [value]) {
      if (item !== undefined && item !== null) {
        search.append(name, String(item));
      }
    }
  }
  const query = search.toString();
  return `${BASE}${filled}${query ? `?${query}` : ""}`;
}

export type ClientScope = {
  /** Sent as X-Workspace-Id. Null for the /workspaces operations. */
  workspaceId: string | null;
  /** Checks a key that is not stored yet. Otherwise the stored key is used. */
  apiKey?: string;
};

async function send<Result>(
  method: Method,
  path: string,
  options: LooseOptions = {},
  scope: ClientScope,
): Promise<Result> {
  const headers: Record<string, string> = {
    accept: "application/json",
    ...authHeaders(scope.apiKey),
  };
  if (scope.workspaceId !== null) {
    headers["x-workspace-id"] = scope.workspaceId;
  }
  const hasBody = options.body !== undefined;
  if (hasBody) {
    headers["content-type"] = options.contentType ?? "application/json";
  }

  let response: Response;
  try {
    response = await fetch(buildUrl(path, options), {
      method: method.toUpperCase(),
      headers,
      body: hasBody ? JSON.stringify(options.body) : undefined,
      signal: options.signal,
    });
  } catch (error) {
    if (options.signal?.aborted) {
      throw error;
    }
    throw noResponseError();
  }
  if (!response.ok) {
    throw await apiErrorFrom(response);
  }
  if (response.status === 204) {
    return undefined as Result;
  }
  return (await response.json()) as Result;
}

type Call<M extends Method> = <P extends PathOf<M>>(
  path: P,
  ...options: OptionsArg<OperationOf<M, P>>
) => Promise<ResultOf<OperationOf<M, P>>>;

export type ApiClient = {
  get: Call<"get">;
  post: Call<"post">;
  put: Call<"put">;
  patch: Call<"patch">;
  delete: Call<"delete">;
};

/** A typed call of each HTTP method, for one workspace. */
export function apiClient(scope: ClientScope): ApiClient {
  const call =
    (method: Method) =>
    <Result>(path: string, options?: LooseOptions) =>
      send<Result>(method, path, options, scope);
  return {
    get: call("get") as Call<"get">,
    post: call("post") as Call<"post">,
    put: call("put") as Call<"put">,
    patch: call("patch") as Call<"patch">,
    delete: call("delete") as Call<"delete">,
  };
}

/** The client of the /workspaces operations, which take no workspace. */
export const unscoped = (apiKey?: string): ApiClient => apiClient({ workspaceId: null, apiKey });

/** The client of everything else. */
export const inWorkspace = (workspaceId: string): ApiClient => apiClient({ workspaceId });
