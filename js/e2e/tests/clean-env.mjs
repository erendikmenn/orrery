// Preloaded before the tests (`node --import`): the suite talks only to the
// orrery under test, so the shell's LangSmith settings (API keys,
// endpoints, projects, workspaces) are dropped before the SDK reads them.
for (const name of Object.keys(process.env)) {
  if (name.startsWith("LANGSMITH_") || name.startsWith("LANGCHAIN_")) {
    delete process.env[name];
  }
}
