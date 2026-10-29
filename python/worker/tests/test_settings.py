import pytest

from orrery_worker.settings import Settings, SettingsError

TOKEN = "orrw_abcdefghijkl_" + "s" * 43


def test_defaults_come_with_a_token() -> None:
    settings = Settings.from_env({"ORRERY_WORKER_TOKEN": TOKEN})
    assert settings.url == "http://127.0.0.1:8484"
    assert settings.api == "http://127.0.0.1:8484/api/v1"
    assert settings.llm_base_url == "http://127.0.0.1:8484/api/v1/worker/llm"
    assert settings.concurrency == 4
    assert settings.kinds == ()
    assert settings.worker_id
    # The token never shows in a repr.
    assert TOKEN not in repr(settings)


def test_settings_parse_and_are_checked() -> None:
    settings = Settings.from_env(
        {
            "ORRERY_WORKER_TOKEN": TOKEN,
            "ORRERY_WORKER_URL": "https://orrery.example/",
            "ORRERY_WORKER_ID": "pod-1",
            "ORRERY_WORKER_CONCURRENCY": "8",
            "ORRERY_WORKER_KINDS": "credential_check, evaluate_run",
            "ORRERY_WORKER_LOG_FORMAT": "json",
        }
    )
    assert settings.url == "https://orrery.example"
    assert settings.concurrency == 8
    assert settings.kinds == ("credential_check", "evaluate_run")
    assert settings.log_format == "json"
    for env, name in [
        ({}, "ORRERY_WORKER_TOKEN"),
        ({"ORRERY_WORKER_TOKEN": "orr_key"}, "ORRERY_WORKER_TOKEN"),
        ({"ORRERY_WORKER_TOKEN": TOKEN, "ORRERY_WORKER_URL": "ftp://x"}, "ORRERY_WORKER_URL"),
        (
            {"ORRERY_WORKER_TOKEN": TOKEN, "ORRERY_WORKER_CONCURRENCY": "100"},
            "ORRERY_WORKER_CONCURRENCY",
        ),
        (
            {"ORRERY_WORKER_TOKEN": TOKEN, "ORRERY_WORKER_CONCURRENCY": "many"},
            "ORRERY_WORKER_CONCURRENCY",
        ),
        ({"ORRERY_WORKER_TOKEN": TOKEN, "ORRERY_WORKER_ID": "a b"}, "ORRERY_WORKER_ID"),
        (
            {"ORRERY_WORKER_TOKEN": TOKEN, "ORRERY_WORKER_LOG_FORMAT": "xml"},
            "ORRERY_WORKER_LOG_FORMAT",
        ),
    ]:
        with pytest.raises(SettingsError, match=name) as error:
            Settings.from_env(env)
        assert "orr_key" not in str(error.value)
