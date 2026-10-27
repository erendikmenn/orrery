# orrery-worker

The orrery evaluation worker: consumes jobs from the orrery job queue, runs
LLM-as-judge and code evaluators through a thin OpenAI-compatible adapter,
and writes the results back as feedback through the orrery API.
