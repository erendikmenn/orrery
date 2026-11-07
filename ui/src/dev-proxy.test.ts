import { EventEmitter } from "node:events";

import { describe, expect, it } from "vitest";

import { DEV_TARGET, devProxy, forwardedOrigin } from "./dev-proxy.ts";

describe("the dev server's proxy", () => {
  it("forwards a page of the dev server as orrery's own origin", () => {
    expect(forwardedOrigin("http://localhost:5173", "localhost:5173", DEV_TARGET)).toBe(
      "http://127.0.0.1:8484",
    );
    expect(forwardedOrigin("http://127.0.0.1:5174", "127.0.0.1:5174", DEV_TARGET)).toBe(
      "http://127.0.0.1:8484",
    );
    expect(forwardedOrigin("http://[::1]:5173", "[::1]:5173", DEV_TARGET)).toBe(
      "http://127.0.0.1:8484",
    );
  });

  it("forwards any other origin unchanged, so orrery still refuses it", () => {
    expect(forwardedOrigin("https://example.com", "localhost:5173", DEV_TARGET)).toBe(
      "https://example.com",
    );
    expect(forwardedOrigin("http://localhost:5174", "localhost:5173", DEV_TARGET)).toBe(
      "http://localhost:5174",
    );
    // A name that resolves to this machine is still another site's page.
    expect(forwardedOrigin("http://rebound.example:5173", "rebound.example:5173", DEV_TARGET)).toBe(
      "http://rebound.example:5173",
    );
    expect(forwardedOrigin("null", "localhost:5173", DEV_TARGET)).toBe("null");
  });

  it("adds no origin to a request that had none", () => {
    expect(forwardedOrigin(undefined, "localhost:5173", DEV_TARGET)).toBeUndefined();
  });

  it("sends /api and /langsmith to orrery, with its Host and the forwarded origin", () => {
    const proxy = devProxy();
    expect(Object.keys(proxy)).toEqual(["/api", "/langsmith"]);
    const options = proxy["/api"];
    expect(options?.target).toBe(DEV_TARGET);
    expect(options?.changeOrigin).toBe(true);

    const emitter = new EventEmitter();
    options?.configure?.(emitter as never, options);
    const sent = new Map<string, string>();
    const request = { setHeader: (name: string, value: string) => sent.set(name, value) };
    emitter.emit("proxyReq", request, {
      headers: { origin: "http://localhost:5173", host: "localhost:5173" },
    });
    expect(sent.get("origin")).toBe("http://127.0.0.1:8484");
  });
});
