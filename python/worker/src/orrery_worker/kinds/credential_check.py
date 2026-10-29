"""``credential_check``: one minimal chat completion with the job's
credential, through orrery's LLM proxy, so a connection test covers the
whole path (queue, worker, proxy, provider)."""

from __future__ import annotations

import time
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from orrery_worker.registry import JobContext

DEFAULT_PROMPT = "Reply with the word OK."


async def credential_check(ctx: JobContext) -> dict[str, Any]:
    """Calls the job's model once; the result is ``CredentialCheckResult``."""
    payload = ctx.job.payload
    prompt = payload.get("prompt")
    max_tokens = payload.get("max_tokens")
    started = time.monotonic()
    answer = await ctx.llm.chat(
        [{"role": "user", "content": prompt if isinstance(prompt, str) else DEFAULT_PROMPT}],
        max_tokens=max_tokens if isinstance(max_tokens, int) else 16,
        temperature=0,
    )
    model = payload.get("model")
    return {
        "ok": True,
        "model": model if isinstance(model, str) else answer.model,
        "latency_ms": round((time.monotonic() - started) * 1000, 3),
    }
