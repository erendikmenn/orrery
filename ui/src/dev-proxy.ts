import type { ProxyOptions } from "vite";

/** Where `just run` serves orrery. */
export const DEV_TARGET = "http://127.0.0.1:8484";

const LOOPBACK = new Set(["localhost", "127.0.0.1", "[::1]"]);

/**
 * The Origin to forward for a request through the dev server. A page of the dev server
 * itself sends that server's origin, which orrery does not admit, so it is forwarded as
 * orrery's own: the browser still sent it from the same page. Any other origin, such as
 * a page of another site posting to the dev server, goes through unchanged, and orrery
 * refuses it as it would without the proxy.
 */
export function forwardedOrigin(
  origin: string | undefined,
  host: string | undefined,
  target: string,
): string | undefined {
  if (origin === undefined || host === undefined) {
    return origin;
  }
  let own: URL;
  try {
    own = new URL(`http://${host}`);
  } catch {
    return origin;
  }
  const sameOrigin = origin === own.origin;
  return sameOrigin && LOOPBACK.has(own.hostname) ? new URL(target).origin : origin;
}

/** The proxy of `just ui-dev`: docs/ui.md section 5. */
export function devProxy(target: string = DEV_TARGET): Record<string, ProxyOptions> {
  const options: ProxyOptions = {
    target,
    // orrery admits a request by its Host, which must name orrery.
    changeOrigin: true,
    configure: (proxy) => {
      proxy.on("proxyReq", (request, incoming) => {
        const origin = forwardedOrigin(incoming.headers.origin, incoming.headers.host, target);
        if (origin !== undefined) {
          request.setHeader("origin", origin);
        }
      });
    },
  };
  return { "/api": options, "/langsmith": options };
}
