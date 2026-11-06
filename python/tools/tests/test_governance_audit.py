"""GOV-004, GOV-005 and WRK-015: repository rules checked over the source tree.

Each rule is a small function of source text, so a test can also hand it a
violation and prove the audit would see one.
"""

from __future__ import annotations

import ast
import importlib
import re
import sys
import tomllib
from pathlib import Path

PYTHON = Path(__file__).resolve().parents[2]
REPO = PYTHON.parent
sys.path.insert(0, str(PYTHON / "e2e/src"))
providers = importlib.import_module("orrery_e2e.providers")

MAX_TOKENS = 128
MAX_PROMPT_WORDS = 16
PLACEHOLDER = re.compile(r"\{\{?[^{}]*\}?\}")


def token_limits(source: str) -> list[int]:
    """Every literal ``max_tokens``, as a call keyword or as a request dictionary key."""
    found = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.keyword) and node.arg == "max_tokens":
            found.append(node.value)
        elif isinstance(node, ast.Dict):
            found += [
                value
                for key, value in zip(node.keys, node.values, strict=True)
                if isinstance(key, ast.Constant) and key.value == "max_tokens"
            ]
    return [n.value for n in found if isinstance(n, ast.Constant) and isinstance(n.value, int)]


def prompts(source: str) -> list[str]:
    """Literal chat message texts, with template placeholders removed."""
    found = []
    for node in ast.walk(ast.parse(source)):
        if not isinstance(node, ast.Dict):
            continue
        keys = [key.value for key in node.keys if isinstance(key, ast.Constant)]
        if "role" not in keys or "content" not in keys:
            continue
        content = node.values[keys.index("content")]
        if isinstance(content, ast.Constant) and isinstance(content.value, str):
            found.append(PLACEHOLDER.sub("", content.value))
        elif isinstance(content, ast.JoinedStr):
            parts = [p.value for p in content.values if isinstance(p, ast.Constant)]
            found.append("".join(str(part) for part in parts))
    return found


def exact_answer_assertions(source: str) -> list[int]:
    """Lines comparing a model's answer text with a literal: never a structural check."""
    lines = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Assert) and isinstance(node.test, ast.Compare):
            sides = [node.test.left, *node.test.comparators]
            answer = any(".choices" in ast.unparse(side) for side in sides)
            literal = any(isinstance(side, ast.Constant) for side in sides)
            if answer and literal:
                lines.append(node.lineno)
    return lines


def llm_tests() -> list[Path]:
    tests = (PYTHON / "e2e/tests").glob("test_*.py")
    return sorted(path for path in tests if "llm_provider" in path.read_text())


def test_gov004_llm_tests_keep_prompts_and_outputs_tiny_and_assert_structure() -> None:
    paths = llm_tests()
    assert len(paths) >= 8, "the shared fixture's users moved: this audit lost its subjects"
    seen = []
    for path in paths:
        source = path.read_text()
        seen += token_limits(source)
        assert all(limit <= MAX_TOKENS for limit in token_limits(source)), path.name
        for prompt in prompts(source):
            assert len(prompt.split()) <= MAX_PROMPT_WORDS, (path.name, prompt)
        assert exact_answer_assertions(source) == [], path.name
    assert seen, "no literal token limit was found: the audit parsed nothing"


def test_gov004_the_audit_sees_large_limits_long_prompts_and_exact_answers() -> None:
    source = (
        "def test_x(client):\n"
        "    r = client.create(max_tokens=4096, messages=[\n"
        "        {'role': 'user', 'content': 'please write a very long essay about the whole "
        "history of tracing and every one of its many tools'}])\n"
        "    assert r.choices[0].message.content == 'hello'\n"
    )
    assert token_limits(source) == [4096]
    assert len(prompts(source)[0].split()) > MAX_PROMPT_WORDS
    assert exact_answer_assertions(source) == [4]


def test_gov004_the_default_models_are_the_documented_chain() -> None:
    agents = (REPO / "AGENTS.md").read_text()
    chain = [(p.name, p.default_model, p.base_url) for p in providers.PROVIDERS]
    assert [name for name, _, _ in chain] == ["openai", "anthropic", "openrouter"]
    for _, model, url in chain:
        assert f"`{model}`" in agents
        assert url in agents


def forbidden_mock_packages(manifest: str) -> list[str]:
    """Package names of a Cargo.lock or manifest that fake a database or a server."""
    names = re.findall(r'^name = "([^"]+)"', manifest, re.MULTILINE)
    return [name for name in names if "mock" in name or name in ("sqlx-mock", "clickhouse-mock")]


def s3_test_refuses_to_pass(source: str) -> bool:
    """The S3 test must panic without its settings: a skip would report a pass."""
    guard = re.search(
        r'let Ok\(\w+\) = std::env::var\("ORRERY_TEST_S3_URL"\) else \{(.*?)\};', source, re.S
    )
    return guard is not None and "panic!" in guard[1] and "return" not in guard[1]


def store_test_files() -> list[Path]:
    return [
        path
        for path in (REPO / "crates").rglob("*.rs")
        if "needs containers: just test-integration" in path.read_text()
    ]


def test_gov005_integration_tests_use_real_stores_and_isolate_themselves() -> None:
    assert forbidden_mock_packages((REPO / "Cargo.lock").read_text()) == []
    files = store_test_files()
    assert len(files) > 40
    fresh = re.compile(r"orrery_it_|TestDatabase|Fixture|support::|common::|Harness|testing::")
    # The S3 test has its own per-run prefix, checked below.
    alone = [path for path in files if not fresh.search(path.read_text())]
    assert [path.name for path in alone] == ["s3.rs"]
    s3 = (REPO / "crates/orrery-blob/tests/s3.rs").read_text()
    assert "orrery-it-{}" in s3
    for helper, drop in (
        ("crates/orrery-meta/src/testing.rs", "DROP DATABASE"),
        ("crates/orrery-storage/src/testing.rs", "DROP DATABASE"),
    ):
        source = (REPO / helper).read_text()
        assert "orrery_it_" in source, helper
        assert drop in source, helper
    assert not [
        path
        for path in (REPO / "crates").rglob("*.rs")
        if re.search(
            r"impl (?:orrery_storage::)?Storage for (?!ClickHouseStorage)", path.read_text()
        )
    ], "a second Storage implementation is a mock of ClickHouse"


def test_gov005_the_s3_test_fails_without_its_settings() -> None:
    assert s3_test_refuses_to_pass((REPO / "crates/orrery-blob/tests/s3.rs").read_text())


def test_gov005_the_audit_sees_a_mock_and_a_skipping_s3_test() -> None:
    assert forbidden_mock_packages('name = "serde"\nname = "mockall"\n') == ["mockall"]
    skipping = 'let Ok(url) = std::env::var("ORRERY_TEST_S3_URL") else { return; };'
    assert not s3_test_refuses_to_pass(skipping)


WORKER = PYTHON / "worker"
STORE_PACKAGES = re.compile(r"psycopg|asyncpg|sqlalchemy|clickhouse|sqlx|redis", re.IGNORECASE)
PROVIDER_PACKAGES = re.compile(r"\b(openai|anthropic|litellm|cohere|mistralai)\b", re.IGNORECASE)


def third_party_imports(source: str) -> set[str]:
    found: set[str] = set()
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Import):
            found.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            found.add(node.module.split(".")[0])
    return found - set(sys.stdlib_module_names) - {"orrery_worker"}


def worker_environment_names(source: str) -> set[str]:
    return set(re.findall(r"\b(?:ORRERY_[A-Z0-9_]+|[A-Z]+_API_KEY)\b", source))


def test_wrk015_the_worker_reaches_orrery_over_http_only_and_needs_no_provider_key() -> None:
    project = tomllib.loads((WORKER / "pyproject.toml").read_text())["project"]
    assert [item.split("==")[0] for item in project["dependencies"]] == ["httpx"]
    for dependency in project["dependencies"]:
        assert not STORE_PACKAGES.search(dependency)
        assert not PROVIDER_PACKAGES.search(dependency)
    sources = sorted((WORKER / "src").rglob("*.py"))
    assert len(sources) > 5
    for path in sources:
        source = path.read_text()
        assert third_party_imports(source) <= {"httpx"}, path.name
        names = worker_environment_names(source)
        assert all(name.startswith("ORRERY_WORKER_") for name in names), (path.name, names)


def test_wrk015_the_audit_sees_a_store_driver_or_a_provider_key() -> None:
    assert third_party_imports("import psycopg\nimport json\n") == {"psycopg"}
    assert STORE_PACKAGES.search("psycopg")
    assert PROVIDER_PACKAGES.search("openai")
    names = worker_environment_names('os.environ["OPENAI_API_KEY"], "ORRERY_DATABASE_URL"')
    assert names == {"OPENAI_API_KEY", "ORRERY_DATABASE_URL"}
