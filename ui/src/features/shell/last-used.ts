/** Per-browser conveniences: losing them only means starting from the default. */

const WORKSPACE_KEY = "orrery.last-workspace";
const projectKey = (workspaceId: string) => `orrery.last-project.${workspaceId}`;

function read(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // A convenience only.
  }
}

export const lastWorkspace = () => read(WORKSPACE_KEY);
export const rememberWorkspace = (workspaceId: string) => write(WORKSPACE_KEY, workspaceId);
export const lastProject = (workspaceId: string) => read(projectKey(workspaceId));
export const rememberProject = (workspaceId: string, projectId: string) =>
  write(projectKey(workspaceId), projectId);
