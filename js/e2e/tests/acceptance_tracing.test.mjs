// B-2: a failed parent cannot discard a queued child or disable streaming.
import assert from "node:assert/strict";
import { test } from "node:test";
import { getCurrentRunTree, traceable } from "langsmith/traceable";
import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

test(
  "acceptance failed parent preserves gzip child batches and anonymous marker",
  { skip },
  async () => {
    const client = makeClient();
    const project = uniqueProject("js-failure");
    const ids = {};
    const requests = [];
    const original = globalThis.fetch;
    globalThis.fetch = async (input, init = {}) => {
      const url = typeof input === "string" ? input : input.url;
      const response = await original(input, init);
      if (url.endsWith("/runs/multipart")) {
        const headers = new Headers(init.headers);
        requests.push({
          anonymousMarker: headers.get("x-api-key") === "undefined",
          encoding: headers.get("content-encoding"),
          streamed: init.body instanceof ReadableStream,
          status: response.status,
        });
      }
      return response;
    };
    const child = traceable(
      async () => {
        ids.child = getCurrentRunTree().id;
        return {
          text: "ok",
          usage_metadata: {
            input_tokens: 2,
            output_tokens: 1,
            total_tokens: 3,
          },
        };
      },
      { name: "child", run_type: "llm" },
    );
    const parent = traceable(
      async () => {
        ids.parent = getCurrentRunTree().id;
        await child();
        throw new Error("deliberate-parent-failure");
      },
      { name: "parent", client, project_name: project, tracingEnabled: true },
    );
    try {
      await assert.rejects(parent(), /deliberate-parent-failure/);
      await client.awaitPendingTraceBatches();
    } finally {
      globalThis.fetch = original;
    }
    assert.ok(requests.length > 0);
    for (const request of requests) {
      assert.deepEqual(request, {
        anonymousMarker: true,
        encoding: "gzip",
        streamed: true,
        status: 202,
      });
    }
    assert.equal(client.multipartStreamingDisabled, false);
    const root = await client.readRun(ids.parent);
    const leaf = await client.readRun(ids.child);
    assert.equal(root.status, "error");
    assert.match(root.error, /deliberate-parent-failure/);
    assert.ok(root.end_time);
    assert.equal(leaf.status, "success");
    assert.equal(leaf.parent_run_id, ids.parent);
    assert.equal(leaf.trace_id, ids.parent);
    assert.equal(leaf.total_tokens, 3);
    assert.equal(root.total_tokens, 3);
    assert.equal(leaf.outputs.text, "ok");
    const listed = [];
    for await (const run of client.listRuns({ projectName: project }))
      listed.push(run.id);
    assert.deepEqual(listed.sort(), [ids.parent, ids.child].sort());
    const response = await fetch(`${endpoint}/api/v1/runs/${ids.parent}`);
    assert.equal(response.status, 200);
    const native = await response.json();
    assert.equal(native.status, "error");
    assert.equal(native.total_tokens, 3);
    assert.match(native.error.value, /deliberate-parent-failure/);
  },
);

test(
  "acceptance undefined marker cannot authenticate against required-key mode",
  {
    skip:
      process.env.ORRERY_E2E_AUTH_ENDPOINT && process.env.ORRERY_E2E_API_KEY
        ? false
        : "authenticated orrery required",
  },
  async () => {
    const authEndpoint = process.env.ORRERY_E2E_AUTH_ENDPOINT.replace(
      /\/+$/,
      "",
    );
    const { Client } = await import("langsmith");
    const client = new Client({
      apiUrl: `${authEndpoint}/langsmith`,
      apiKey: undefined,
      autoBatchTracing: false,
    });
    const { randomUUID } = await import("node:crypto");
    const id = randomUUID();
    await assert.rejects(
      client.createRun({
        id,
        name: "must-not-store",
        run_type: "chain",
        inputs: { n: 1 },
        start_time: Date.now(),
        project_name: uniqueProject("js-anonymous-refusal"),
      }),
    );
    const response = await fetch(`${authEndpoint}/api/v1/runs/${id}`, {
      headers: { "x-api-key": process.env.ORRERY_E2E_API_KEY },
    });
    assert.equal(response.status, 404);
    assert.equal((await response.json()).error.code, "not_found");
  },
);
