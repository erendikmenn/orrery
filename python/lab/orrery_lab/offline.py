"""The switches that keep a framework app from calling home. Standard library only."""

from __future__ import annotations

from pathlib import Path


def offline_switches(crewai_storage: Path) -> dict[str, str]:
    """Environment for an app process; CrewAI writes its state under ``crewai_storage``."""
    return {
        "CREWAI_DISABLE_TELEMETRY": "true",
        "CREWAI_DISABLE_VERSION_CHECK": "true",
        "CREWAI_STORAGE_DIR": str(crewai_storage),
        "CREWAI_TRACING_ENABLED": "false",
        "OTEL_SDK_DISABLED": "false",
        "HF_HUB_OFFLINE": "1",
    }
