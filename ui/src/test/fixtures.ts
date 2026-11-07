import type { components } from "../api/schema.gen.ts";

export const WORKSPACE_ID = "00000000-0000-4000-8000-00000000000a";
export const OTHER_WORKSPACE_ID = "00000000-0000-4000-8000-00000000000b";
export const PROJECT_ID = "00000000-0000-4000-8000-0000000000a1";
export const OTHER_PROJECT_ID = "00000000-0000-4000-8000-0000000000a2";

const AT = "2026-11-01T00:00:00.000000Z";

export function workspace(
  id: string = WORKSPACE_ID,
  name = "Acme Support",
): components["schemas"]["Workspace"] {
  return {
    id,
    organization_id: "00000000-0000-4000-8000-0000000000ff",
    name,
    created_at: AT,
  };
}

export function project(
  id: string = PROJECT_ID,
  name = "default",
  fields: Partial<components["schemas"]["Project"]> = {},
): components["schemas"]["Project"] {
  return {
    id,
    workspace_id: WORKSPACE_ID,
    name,
    kind: "tracing",
    metadata: {},
    start_time: AT,
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}
