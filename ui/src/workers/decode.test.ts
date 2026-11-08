import { afterEach, describe, expect, it, vi } from "vitest";

import type { decodeFullPayload, decodeRun as DecodeRun } from "./decoders.ts";

type Handlers = {
  onmessage: ((event: { data: unknown }) => void) | null;
  onerror: (() => void) | null;
};

/** Records the workers started and what each was asked. Tests answer by hand. */
function installFakeWorker() {
  const created: (Handlers & { messages: { id: number; kind: string; text: string }[] })[] = [];
  class FakeWorker implements Handlers {
    onmessage: Handlers["onmessage"] = null;
    onerror: Handlers["onerror"] = null;
    messages: { id: number; kind: string; text: string }[] = [];

    constructor() {
      created.push(this);
    }

    postMessage(message: { id: number; kind: string; text: string }) {
      this.messages.push(message);
    }
  }
  vi.stubGlobal("Worker", FakeWorker);
  return created;
}

const loadDecode = async () => {
  vi.resetModules();
  return import("./decode.ts");
};

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("decoding", () => {
  it("runs on the main thread when there is no Worker", async () => {
    const { decodePayload } = await loadDecode();
    await expect(decodePayload("[1]")).resolves.toHaveLength(3);
  });

  it("sends a run to the worker and resolves with its answer", async () => {
    const workers = installFakeWorker();
    const { decodeRun } = await loadDecode();
    const pending = decodeRun("{}");
    const worker = workers[0];
    expect(worker?.messages[0]?.kind).toBe("run");
    worker?.onmessage?.({ data: { id: worker.messages[0]?.id, result: { id: "r" } } });
    await expect(pending).resolves.toEqual({ id: "r" });
  });

  it("rejects when the worker reports a failure", async () => {
    const workers = installFakeWorker();
    const { decodePayload } = await loadDecode();
    const pending = decodePayload("[1");
    const worker = workers[0];
    worker?.onmessage?.({ data: { id: worker.messages[0]?.id, error: "bad json" } });
    await expect(pending).rejects.toThrow("bad json");
  });

  it("decodes what was waiting here when the worker cannot start, and stays here", async () => {
    const workers = installFakeWorker();
    const { decodePayload } = await loadDecode();
    const pending = decodePayload("[1]");
    workers[0]?.onerror?.();
    await expect(pending).resolves.toHaveLength(3);
    await expect(decodePayload("[2]")).resolves.toHaveLength(3);
    expect(workers).toHaveLength(1);
  });

  it("keeps a small trace on the main thread and sends a large one to the worker", async () => {
    const workers = installFakeWorker();
    const { decodeTrace } = await loadDecode();
    const small = JSON.stringify({ trace_id: "t", runs: [], run_count: 0 });
    await expect(decodeTrace(small)).resolves.toMatchObject({ traceId: "t" });
    expect(workers).toHaveLength(0);

    const large = JSON.stringify({
      trace_id: "t",
      runs: [],
      run_count: 0,
      pad: "x".repeat(1_100_000),
    });
    const pending = decodeTrace(large);
    expect(workers[0]?.messages[0]?.kind).toBe("trace");
    const decoded = await (async () => {
      workers[0]?.onmessage?.({
        data: { id: workers[0]?.messages[0]?.id, result: { traceId: "t" } },
      });
      return pending;
    })();
    expect(decoded).toEqual({ traceId: "t" });
  });
});

describe("the run decoder", () => {
  const load = async (): Promise<{
    decodeRun: typeof DecodeRun;
    decodeFullPayload: typeof decodeFullPayload;
    errorText: (typeof import("./decoders.ts"))["errorText"];
  }> => import("./decoders.ts");

  it("keeps payload numbers exact and splits payloads from the plain fields", async () => {
    const { decodeRun, errorText } = await load();
    const body = `{
      "id": "r1", "status": "error",
      "inputs": {"offloaded": false, "value": {"n": 12345678901234567890}},
      "outputs": {"offloaded": true, "preview": "{\\"a\\":", "size_bytes": 90000},
      "error": {"offloaded": false, "value": "boom"},
      "extra": {"offloaded": false, "value": {"metadata": {"m": 1.10}, "x": 1}},
      "usage_details": {"input_tokens": 3},
      "attributes": null,
      "tags": ["t"], "metadata": {}, "event_count": 1, "links": []
    }`;
    const decoded = decodeRun(body);
    expect(decoded.id).toBe("r1");
    expect(decoded.tags).toEqual(["t"]);
    const inputs = decoded.payloads.inputs;
    expect(inputs?.kind).toBe("inline");
    expect(inputs?.kind === "inline" && inputs.lines.map((line) => line.text)).toEqual([
      "{",
      "12345678901234567890",
      "}",
    ]);
    expect(decoded.payloads.outputs).toEqual({
      kind: "offloaded",
      preview: '{"a":',
      sizeBytes: 90000,
    });
    expect(errorText(decoded.payloads.error)).toBe("boom");
    expect(decoded.metadataLines?.map((line) => line.text)).toContain("1.10");
    expect(decoded.usageLines?.[1]?.text).toBe("3");
    expect(decoded.attributeLines).toBeNull();
    expect(decoded.payloads.serialized).toBeUndefined();
  });

  it("reads the whole payload of getRunPayload", async () => {
    const { decodeFullPayload: read } = await load();
    expect(read('"full"').map((line) => line.text)).toEqual(["full"]);
  });

  it("keeps a repeated key's last value out of the plain fields only", async () => {
    const { decodeRun } = await load();
    expect(decodeRun('{"id":"a","id":"b"}').id).toBe("b");
  });
});
