import type { components } from "./schema.gen.ts";

type ErrorBody = components["schemas"]["Error"];

/** Any failed call to /api/v1. `status` 0 means no response arrived. */
export class ApiError extends Error {
  override readonly name = "ApiError";
  readonly status: number;
  readonly code: string;
  readonly requestId: string | null;
  readonly details: Record<string, unknown> | null;
  readonly retryAfterSeconds: number | null;

  constructor(
    status: number,
    code: string,
    message: string,
    requestId: string | null = null,
    details: Record<string, unknown> | null = null,
    retryAfterSeconds: number | null = null,
  ) {
    super(message);
    this.status = status;
    this.code = code;
    this.requestId = requestId;
    this.details = details;
    this.retryAfterSeconds = retryAfterSeconds;
  }

  /** The request field the server refused, from `details.field`. */
  get field(): string | null {
    const field = this.details?.field;
    return typeof field === "string" ? field : null;
  }
}

function parseRetryAfter(value: string | null): number | null {
  if (value === null || !/^\d+$/.test(value.trim())) {
    return null;
  }
  return Number(value);
}

function parseBody(text: string): ErrorBody["error"] | null {
  try {
    const parsed = JSON.parse(text) as Partial<ErrorBody> | null;
    const error = parsed?.error;
    return typeof error?.code === "string" && typeof error.message === "string" ? error : null;
  } catch {
    return null;
  }
}

export const isNotFound = (error: unknown): boolean =>
  error instanceof ApiError && error.status === 404;

/** Not every failure has an `Error` body: a proxy in front of orrery may answer. */
export async function apiErrorFrom(response: Response): Promise<ApiError> {
  const body = parseBody(await response.text().catch(() => ""));
  return new ApiError(
    response.status,
    body?.code ?? "http_error",
    body?.message ?? `The server answered ${response.status}.`,
    response.headers.get("x-request-id"),
    body?.details ?? null,
    parseRetryAfter(response.headers.get("retry-after")),
  );
}

export function noResponseError(): ApiError {
  return new ApiError(0, "no_response", "The server did not answer.");
}

/** What every error view shows. docs/ui.md section 4.6. */
export type ErrorDisplay = {
  title: string;
  message: string;
  requestId: string | null;
  /** Whether trying the same thing again can help. */
  canRetry: boolean;
};

const ADMISSION_REFUSAL = "request authority or origin is not allowed";

function explain(error: ApiError): Pick<ErrorDisplay, "title" | "message" | "canRetry"> {
  const given = { message: error.message };
  switch (error.status) {
    case 0:
      return { title: "No answer from orrery", ...given, canRetry: true };
    case 400:
      return { title: "The request was refused", ...given, canRetry: false };
    case 401:
      return { title: "Sign-in needed", ...given, canRetry: false };
    case 403:
      return error.message === ADMISSION_REFUSAL
        ? {
            title: "This address is not admitted",
            message:
              "orrery refused the address this page was opened at. Open it at an address orrery admits, or add this one to ORRERY_HTTP_ALLOWED_ORIGINS.",
            canRetry: false,
          }
        : {
            title: "Not allowed",
            message: `${error.message} A key works only in its own workspace.`,
            canRetry: false,
          };
    case 404:
      return { title: "Not found in this workspace", ...given, canRetry: false };
    case 409:
      return { title: "That conflicts with the current state", ...given, canRetry: false };
    case 413:
      return { title: "The request was too large", ...given, canRetry: false };
    case 422:
      return { title: "The stored credential cannot be used", ...given, canRetry: false };
    case 429:
      return { title: "orrery is busy", ...given, canRetry: true };
    case 501:
      return {
        title: "This process does not serve the API",
        message: "Its role is ingest or worker. Open the UI on a process with the role api or all.",
        canRetry: false,
      };
    case 503:
      return error.retryAfterSeconds === null
        ? {
            title: "An operator is needed",
            message: `${error.message} Retrying will not help until the server's configuration is fixed.`,
            canRetry: false,
          }
        : { title: "orrery is busy", ...given, canRetry: true };
    default:
      return { title: "Something went wrong in orrery", ...given, canRetry: true };
  }
}

/** The one mapping from a failure to what the user reads. */
export function describeError(error: unknown): ErrorDisplay {
  if (error instanceof ApiError) {
    return { ...explain(error), requestId: error.requestId };
  }
  return {
    title: "Something went wrong in this page",
    message: "The page hit an unexpected problem. Reloading may help.",
    requestId: null,
    canRetry: true,
  };
}
