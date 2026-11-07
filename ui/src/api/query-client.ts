import { MutationCache, QueryCache, QueryClient } from "@tanstack/react-query";

import { ApiError } from "./errors.ts";

const MAX_RETRIES = 3;
const DEFAULT_WAIT_MS = 1000;

/** 429, and 503 with Retry-After. A 503 without it needs an operator. */
function isTemporary(error: unknown): error is ApiError {
  return (
    error instanceof ApiError &&
    (error.status === 429 || (error.status === 503 && error.retryAfterSeconds !== null))
  );
}

export function shouldRetry(failures: number, error: unknown): boolean {
  return failures < MAX_RETRIES && isTemporary(error);
}

export function retryDelayMs(_failures: number, error: unknown): number {
  const seconds = error instanceof ApiError ? error.retryAfterSeconds : null;
  return seconds === null ? DEFAULT_WAIT_MS : seconds * 1000;
}

/**
 * Reads wait and retry as docs/ui.md section 4.6 says. Mutations never retry on their
 * own. A 401 anywhere goes to `onUnauthorized`.
 */
export function createQueryClient(options: { onUnauthorized?: () => void } = {}): QueryClient {
  const onError = (error: unknown) => {
    if (error instanceof ApiError && error.status === 401) {
      options.onUnauthorized?.();
    }
  };
  return new QueryClient({
    queryCache: new QueryCache({ onError }),
    mutationCache: new MutationCache({ onError }),
    defaultOptions: {
      queries: {
        retry: shouldRetry,
        retryDelay: retryDelayMs,
        staleTime: 5000,
        refetchOnWindowFocus: false,
      },
      mutations: { retry: false },
    },
  });
}

/** Every workspace-scoped query key starts with the workspace. Keys never hold a secret. */
export const workspaceKey = <const Rest extends readonly unknown[]>(
  workspaceId: string,
  ...rest: Rest
) => [workspaceId, ...rest] as const;
