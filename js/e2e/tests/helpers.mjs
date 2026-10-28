// Shared helpers of the JS end-to-end tests.
import { randomUUID } from "node:crypto";

import { Client } from "langsmith";

/** Base URL of the orrery under test; set by scripts/e2e.sh. */
export const endpoint = process.env.ORRERY_E2E_ENDPOINT?.replace(/\/+$/, "");

/** Why the suite is skipped, or false. */
export const skip = endpoint
  ? false
  : "ORRERY_E2E_ENDPOINT is not set; run the suite with `just e2e`";

/** A client of the orrery under test (local mode: no API key). */
export function makeClient() {
  return new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
}

/** A project name no other test uses. */
export function uniqueProject(prefix) {
  return `e2e-${prefix}-${randomUUID().slice(0, 10)}`;
}

/**
 * Records the multipart ingest requests the SDK sends through the global
 * fetch (which it calls at request time): their encoding, whether the
 * body was streamed, and the status orrery answered.
 */
export function recordMultipartRequests() {
  const requests = [];
  const original = globalThis.fetch;
  globalThis.fetch = async (input, init = {}) => {
    const url = typeof input === "string" ? input : input.url;
    const response = await original(input, init);
    if (url.endsWith("/runs/multipart")) {
      const headers = new Headers(init.headers);
      requests.push({
        encoding: headers.get("content-encoding"),
        streamed: init.body instanceof ReadableStream,
        status: response.status,
      });
    }
    return response;
  };
  return {
    requests,
    restore() {
      globalThis.fetch = original;
    },
  };
}
