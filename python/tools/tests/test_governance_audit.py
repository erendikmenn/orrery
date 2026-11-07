"""GOV-004, GOV-005, WRK-015 and the docs' "later" notes: rules checked over the tree.

Each rule is a small function of source text, so a test can also hand it a
violation and prove the audit would see one.
"""

from __future__ import annotations

import ast
import importlib
import json
import re
import sys
import textwrap
import tomllib
from pathlib import Path

PYTHON = Path(__file__).resolve().parents[2]
REPO = PYTHON.parent
sys.path.insert(0, str(PYTHON / "e2e/src"))
providers = importlib.import_module("orrery_e2e.providers")

MAX_TOKENS = 128
#: Reviewed exception. This test sizes a lease reservation against a small token
#: bucket, so the limit must fill most of it; the model answers a few tokens, and
#: the test itself fails above 200 used.
RESERVATION_LIMITS = {"test_worker_jobs.py": 900}
MAX_PROMPT_WORDS = 16
PLACEHOLDER = re.compile(r"\{\{?[^{}]*\}?\}")


def programs(source: str) -> list[ast.Module]:
    """The source and the programs it embeds as strings, for a subprocess to run."""
    tree = ast.parse(source)
    found = [tree]
    for node in ast.walk(tree):
        text = node.value if isinstance(node, ast.Constant) else None
        if isinstance(text, str) and "\n" in text and "max_tokens" in text:
            found.append(ast.parse(textwrap.dedent(text)))
    return found


def limit_expressions(tree: ast.Module) -> list[ast.expr]:
    """Every ``max_tokens`` value, as a call keyword or as a request dictionary key."""
    found: list[ast.expr] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.keyword) and node.arg == "max_tokens":
            found.append(node.value)
        elif isinstance(node, ast.Dict):
            found += [
                value
                for key, value in zip(node.keys, node.values, strict=True)
                if isinstance(key, ast.Constant) and key.value == "max_tokens"
            ]
    return found


def passed_for(tree: ast.Module, parameter: str) -> list[ast.expr]:
    """What each call in the file gives a function for this parameter."""
    functions = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)]
    calls = [
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
    ]
    found: list[ast.expr] = []
    for function in functions:
        names = [argument.arg for argument in function.args.args]
        if parameter not in names:
            continue
        for call in calls:
            if call.func.id == function.name:  # type: ignore[attr-defined]
                found += [k.value for k in call.keywords if k.arg == parameter]
                found += call.args[names.index(parameter) : names.index(parameter) + 1]
    return found


def resolved(tree: ast.Module, value: ast.expr, seen: frozenset[str]) -> list[int | None]:
    """The integers an expression can be; None marks one the audit cannot read."""
    if isinstance(value, ast.Constant) and isinstance(value.value, int):
        return [value.value]
    if not isinstance(value, ast.Name) or value.id in seen:
        return [None]
    seen |= {value.id}
    assigned = [
        node.value
        for node in tree.body
        if isinstance(node, ast.Assign)
        and any(isinstance(target, ast.Name) and target.id == value.id for target in node.targets)
    ]
    sources = assigned or passed_for(tree, value.id)
    return [item for source in sources for item in resolved(tree, source, seen)] or [None]


def token_limits(source: str) -> list[int | None]:
    """Each ``max_tokens`` value through constants and helper arguments, embedded code too."""
    return [
        limit
        for tree in programs(source)
        for value in limit_expressions(tree)
        for limit in resolved(tree, value, frozenset())
    ]


def unlimited_calls(source: str) -> list[int]:
    """Lines of chat completion calls that name no limit and expand no keywords."""
    lines = []
    for tree in programs(source):
        for node in ast.walk(tree):
            if (
                isinstance(node, ast.Call)
                and ast.unparse(node.func).endswith("completions.create")
                and not any(k.arg in ("max_tokens", None) for k in node.keywords)
            ):
                lines.append(node.lineno)
    return lines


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


def holds_answer(node: ast.AST, names: set[str], helpers: set[str]) -> bool:
    """Whether an expression's value is model text, through its own methods and helpers."""
    if isinstance(node, ast.Call):
        name = ast.unparse(node.func)
        # A length is structure; an argument of another call is not its result.
        if name in helpers or (name == "str" and holds_answer(node.args[0], names, helpers)):
            return True
        return name != "len" and holds_answer(node.func, names, helpers)
    if isinstance(node, ast.Attribute) and node.attr == "choices":
        return True
    if isinstance(node, ast.Name):
        return node.id in names
    return any(holds_answer(child, names, helpers) for child in ast.iter_child_nodes(node))


def answer_names(scope: ast.AST, helpers: set[str]) -> set[str]:
    """Variables of one function that hold a model's answer, followed through assignments."""
    names: set[str] = set()
    while True:
        found = set(names)
        for node in ast.walk(scope):
            if isinstance(node, ast.Assign) and holds_answer(node.value, names, helpers):
                found |= {t.id for t in node.targets if isinstance(t, ast.Name)}
        if found == names:
            return names
        names = found


def answer_helpers(tree: ast.Module) -> set[str]:
    """Functions of a file that return a model's answer."""
    functions = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)]
    helpers: set[str] = set()
    while True:
        found = set(helpers)
        for function in functions:
            names = answer_names(function, helpers)
            for node in ast.walk(function):
                if (
                    isinstance(node, ast.Return)
                    and node.value
                    and holds_answer(node.value, names, helpers)
                ):
                    found.add(function.name)
        if found == helpers:
            return helpers
        helpers = found


def exact_answer_assertions(source: str) -> list[int]:
    """Lines comparing a model's answer text with a literal: never a structural check."""
    lines = []
    tree = ast.parse(source)
    helpers = answer_helpers(tree)
    for scope in tree.body:
        names = answer_names(scope, helpers)
        for node in ast.walk(scope):
            if isinstance(node, ast.Assert) and isinstance(node.test, ast.Compare):
                sides = [node.test.left, *node.test.comparators]
                answer = any(holds_answer(side, names, helpers) for side in sides)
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
    for path in paths:
        source = path.read_text()
        limits = token_limits(source)
        assert limits, f"{path.name}: no token limit found"
        assert None not in limits, f"{path.name}: a token limit the audit cannot read"
        ceiling = RESERVATION_LIMITS.get(path.name, MAX_TOKENS)
        assert all(limit <= ceiling for limit in limits if limit is not None), path.name
        assert unlimited_calls(source) == [], path.name
        for prompt in prompts(source):
            assert len(prompt.split()) <= MAX_PROMPT_WORDS, (path.name, prompt)
        assert exact_answer_assertions(source) == [], path.name


def test_gov004_the_reservation_limit_stays_a_reservation() -> None:
    """The exception holds only while the test proves the model used far less."""
    source = (PYTHON / "e2e/tests/test_worker_jobs.py").read_text()
    assert 'usage["prompt_tokens"] + usage["completion_tokens"] < 200' in source
    assert "MAX_TOKENS = 900" in source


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


def test_gov004_the_audit_reads_constants_helpers_and_embedded_programs() -> None:
    assert token_limits("LIMIT = 900\nask(max_tokens=LIMIT)\n") == [900]
    helper = "def ask(text, max_tokens):\n    return {'max_tokens': max_tokens}\nask('a', 7)\n"
    assert token_limits(helper) == [7]
    embedded = 'SCRIPT = """\nclient.create(max_tokens=4096)\n"""\n'
    assert token_limits(embedded) == [4096]
    assert token_limits("ask(max_tokens=settings.limit)\n") == [None]
    assert token_limits("ask(max_tokens=unknown)\n") == [None]


def test_gov004_the_audit_sees_a_call_without_a_limit() -> None:
    assert unlimited_calls("client.chat.completions.create(model='m')\n") == [1]
    assert unlimited_calls("client.chat.completions.create(max_tokens=1)\n") == []
    assert unlimited_calls("client.chat.completions.create(**request)\n") == []


def test_gov004_the_audit_follows_an_answer_through_variables_and_helpers() -> None:
    variable = (
        "def test_x(r):\n"
        "    text = r.choices[0].message.content\n"
        "    clean = text.strip()\n"
        "    assert clean == 'hello'\n"
    )
    assert exact_answer_assertions(variable) == [4]
    helper = (
        "def ask(r):\n"
        "    return r.choices[0].message.content\n"
        "def test_x(r):\n"
        "    assert ask(r) == 'hello'\n"
    )
    assert exact_answer_assertions(helper) == [4]
    structural = "def test_x(r):\n    assert len(r.choices) == 1\n"
    assert exact_answer_assertions(structural) == []
    passed_on = (
        "def test_x(r):\n"
        "    text = r.choices[0].message.content\n"
        "    stored = client.create(value=text)\n"
        "    assert stored.kind == 'model'\n"
        "def test_y(r):\n"
        "    text = read()\n"
        "    assert text == 'stored'\n"
    )
    assert exact_answer_assertions(passed_on) == []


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


def promised_later(text: str) -> list[str]:
    """Tools a document names as coming later, as "(Playwright later)" does."""
    return [name.lower() for name in re.findall(r"\(([A-Za-z][\w.-]*) later\)", text)]


def in_use(tool: str, packages: set[str]) -> bool:
    """Whether the repository already depends on that tool or on a part of it."""
    return any(name == tool or name.startswith((f"{tool}-", f"@{tool}/")) for name in packages)


def repository_packages() -> set[str]:
    """Every package of the Rust and Python lockfiles and the JavaScript manifests."""
    names: set[str] = set()
    for lockfile in (REPO / "Cargo.lock", PYTHON / "uv.lock"):
        names |= set(re.findall(r'^name = "([^"]+)"', lockfile.read_text(), re.MULTILINE))
    for manifest in [REPO / "ui/package.json", *sorted((REPO / "js").glob("*/package.json"))]:
        data = json.loads(manifest.read_text())
        for field in ("dependencies", "devDependencies", "optionalDependencies"):
            names |= set(data.get(field, {}))
    return {name.lower() for name in names}


def test_docs_promise_no_tool_for_later_that_is_already_in_use() -> None:
    packages = repository_packages()
    # One package from each ecosystem, so the audit reads all three.
    assert {"serde", "pytest", "vitest"} <= packages
    documents = [REPO / "AGENTS.md", *sorted((REPO / "docs").rglob("*.md"))]
    stale = [
        (document.relative_to(REPO).as_posix(), tool)
        for document in documents
        for tool in promised_later(document.read_text())
        if in_use(tool, packages)
    ]
    assert stale == []


def test_the_docs_audit_sees_a_tool_promised_for_later_but_in_use() -> None:
    assert promised_later("- **UI:** vitest (Playwright later).") == ["playwright"]
    assert promised_later("local FS now, S3 later") == []
    assert in_use("playwright", {"playwright-core"})
    assert in_use("playwright", {"@playwright/test"})
    assert not in_use("playwright", {"vitest", "playwrights"})
