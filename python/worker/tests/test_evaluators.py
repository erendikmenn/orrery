"""Templates, judge answers, code results and the code sandbox."""

from __future__ import annotations

import errno
import json
import sys
from pathlib import Path
from typing import Any

import pytest

from orrery_worker.evaluators.judge import output_schema, parse_answer, run_judge
from orrery_worker.evaluators.results import EvaluatorError, errors_for, from_code
from orrery_worker.evaluators.sandbox import run_code
from orrery_worker.evaluators.templates import TemplateError, parse, render
from orrery_worker.llm import ChatResult, ProviderRefusedError, Usage

pytestmark = pytest.mark.anyio

CASES = json.loads(
    (Path(__file__).parents[3] / "docs" / "contracts" / "evaluator-templates.json").read_text()
)


@pytest.mark.parametrize("case", CASES["parse"], ids=lambda case: repr(case["template"]))
def test_templates_parse_like_orrery(case: dict[str, Any]) -> None:
    if "variables" in case:
        variables = [str(p) for p in parse(case["template"]) if not isinstance(p, str)]
        assert variables == case["variables"]
    else:
        with pytest.raises(TemplateError):
            parse(case["template"])


@pytest.mark.parametrize("case", CASES["render"], ids=lambda case: repr(case["template"]))
def test_templates_render_like_the_contract(case: dict[str, Any]) -> None:
    if "rendered" in case:
        assert render(case["template"], case["context"]) == case["rendered"]
    else:
        with pytest.raises(EvaluatorError) as raised:
            render(case["template"], case["context"])
        assert case["missing"] in raised.value.detail
        # The job's error never quotes the run.
        assert case["missing"] not in raised.value.public


JUDGE: dict[str, Any] = {
    "messages": [
        {"role": "system", "content": "You grade answers."},
        {"role": "user", "content": "Q: {{inputs.q}} A: {{outputs.a}} R: {{reference_outputs.a}}"},
    ],
    "output_schema": {
        "type": "object",
        "properties": {
            "reasoning": {"type": "string"},
            "correct": {"type": "boolean"},
            "score": {"type": "number", "minimum": 0, "maximum": 1},
            "grade": {"type": "string", "enum": ["good", "bad"]},
            "points": {"type": "integer"},
        },
    },
    "comment_field": "reasoning",
    "model": "m",
    "max_tokens": 50,
}

ANSWER = {"reasoning": "fine", "correct": True, "score": 0.5, "grade": "good", "points": 3}


def test_an_answer_maps_to_scores_values_and_a_comment() -> None:
    results = parse_answer("```json\n" + json.dumps(ANSWER) + "\n```", JUDGE)
    by_key = {r.key: r for r in results}
    assert list(by_key) == ["correct", "score", "grade", "points"]
    assert by_key["correct"].score is True
    assert by_key["score"].score == 0.5
    assert by_key["grade"].value == "good"
    assert by_key["grade"].score is None
    assert by_key["points"].score == 3
    assert all(r.comment == "fine" for r in results)
    schema = output_schema(JUDGE)
    assert list(schema["properties"]) == ["reasoning", "correct", "score", "grade", "points"]
    assert schema["required"] == list(schema["properties"])
    assert schema["additionalProperties"] is False


@pytest.mark.parametrize(
    "answer",
    [
        "not json",
        "[1, 2]",
        json.dumps({**ANSWER, "extra": 1}),
        json.dumps({k: v for k, v in ANSWER.items() if k != "grade"}),
        json.dumps({**ANSWER, "correct": "yes"}),
        json.dumps({**ANSWER, "correct": 1}),
        json.dumps({**ANSWER, "score": 1.5}),
        json.dumps({**ANSWER, "score": True}),
        json.dumps({**ANSWER, "grade": "great"}),
        json.dumps({**ANSWER, "points": 2.5}),
    ],
)
def test_answers_that_do_not_fit_are_evaluator_errors(answer: str) -> None:
    with pytest.raises(EvaluatorError) as raised:
        parse_answer(answer, JUDGE)
    assert "fine" not in raised.value.public


class FakeLLM:
    """Records calls; refuses ``json_schema`` when told to."""

    def __init__(self, content: str, refuse_schema: bool = False) -> None:
        self.content = content
        self.refuse_schema = refuse_schema
        self.calls: list[dict[str, Any]] = []

    async def chat(
        self,
        messages: list[dict[str, Any]],
        *,
        max_tokens: int | None = None,
        temperature: float | None = None,
        response_format: dict[str, Any] | None = None,
    ) -> ChatResult:
        self.calls.append(
            {"messages": messages, "max_tokens": max_tokens, "format": response_format}
        )
        if self.refuse_schema and (response_format or {}).get("type") == "json_schema":
            raise ProviderRefusedError("the LLM proxy answered 422 (provider_rejected)")
        return ChatResult(content=self.content, model="m", usage=Usage(10, 5), raw={})


CONTEXT = {"inputs": {"q": "2+2?"}, "outputs": {"a": "4"}, "reference_outputs": {"a": "4"}}


async def test_a_judge_asks_for_its_schema_and_falls_back_to_json_mode() -> None:
    llm = FakeLLM(json.dumps(ANSWER))
    results = await run_judge(JUDGE, CONTEXT, llm)
    assert len(results) == 4
    call = llm.calls[0]
    assert call["messages"][1]["content"] == "Q: 2+2? A: 4 R: 4"
    assert call["max_tokens"] == 50
    assert call["format"]["type"] == "json_schema"
    assert call["format"]["json_schema"]["strict"] is True

    refusing = FakeLLM(json.dumps(ANSWER), refuse_schema=True)
    await run_judge(JUDGE, CONTEXT, refusing)
    assert [c["format"]["type"] for c in refusing.calls] == ["json_schema", "json_object"]
    assert "JSON Schema" in refusing.calls[1]["messages"][-1]["content"]

    json_mode = FakeLLM(json.dumps(ANSWER))
    await run_judge({**JUDGE, "response_format": "json_object"}, CONTEXT, json_mode)
    assert [c["format"]["type"] for c in json_mode.calls] == ["json_object"]

    with pytest.raises(EvaluatorError):
        await run_judge(JUDGE, {"inputs": {"q": "x"}, "outputs": {"a": "y"}}, FakeLLM("{}"))


def test_code_results_are_checked_against_the_declared_keys() -> None:
    assert from_code({"score": 1}, ["only"])[0].key == "only"
    many = from_code(
        {"results": [{"key": "a", "score": True, "comment": "c"}, {"key": "b", "value": [1]}]},
        ["a", "b"],
    )
    assert [(r.key, r.score, r.value, r.comment) for r in many] == [
        ("a", True, None, "c"),
        ("b", None, [1], None),
    ]
    for bad in [
        None,
        [],
        {"results": "x"},
        {"results": []},
        {"key": "c", "score": 1},
        {"key": "a", "score": "high"},
        {"key": "a", "score": float("nan")},
        {"key": "a", "comment": 3},
        {"key": "a", "extra": 1},
        {"results": [{"key": "a"}, {"key": "a"}]},
        {"score": 1},
    ]:
        with pytest.raises(EvaluatorError):
            from_code(bad, ["a", "b"])
    big = from_code({"key": "a", "value": "v" * 5_000, "comment": "c" * 5_000}, ["a"])[0]
    preview = big.preview()
    assert len(preview["value"]) <= 1_500
    assert len(preview["comment"]) <= 1_500
    errors = errors_for(["a", "b"], EvaluatorError("public", "detail"))
    assert [(e.key, e.is_error, e.comment) for e in errors] == [
        ("a", True, "detail"),
        ("b", True, "detail"),
    ]


RUN = {"id": "r", "inputs": {"q": "2+2?"}, "outputs": {"a": "4"}, "metadata": {}}


async def run(source: str, timeout: int = 10, memory: int = 512) -> Any:
    return await run_code(source, RUN, None, timeout_seconds=timeout, memory_mb=memory)


async def test_code_runs_isolated_and_returns_its_result() -> None:
    source = (
        "import os, sys\n"
        "def evaluate(run, example):\n"
        "    print('noise')\n"
        "    return {'key': 'k', 'score': run['outputs']['a'] == '4',\n"
        "            'value': {'env': dict(os.environ), 'example': example,\n"
        "                      'cwd': os.getcwd(), 'isolated': sys.flags.isolated}}\n"
    )
    result = await run(source)
    assert result["score"] is True
    value = result["value"]
    assert value["env"] == {} or set(value["env"]) <= {"__CF_USER_TEXT_ENCODING", "LC_CTYPE"}
    assert value["example"] is None
    assert "orrery-eval-" in value["cwd"]
    assert value["isolated"] == 1


@pytest.mark.parametrize(
    ("source", "public"),
    [
        ("def evaluate(run, example):\n    return 1 / 0\n", "raised ZeroDivisionError"),
        ("x = 1\n", "raised TypeError"),
        ("def evaluate(run, example):\n    return {'k': {1, 2}}\n", "not JSON"),
        ("def evaluate(run, example):\n    raise SystemExit(3)\n", "raised SystemExit"),
        (
            "import os\ndef evaluate(run, example):\n    os.write(1, b'garbage')\n    return {}\n",
            "stdout",
        ),
        (
            "def evaluate(run, example):\n    return {'big': 'x' * (2 * 1024 * 1024)}\n",
            "too large",
        ),
        ("import os\ndef evaluate(run, example):\n    os._exit(4)\n", "process failed"),
    ],
)
async def test_failing_code_is_an_evaluator_error(source: str, public: str) -> None:
    with pytest.raises(EvaluatorError) as raised:
        await run(source)
    assert public in raised.value.public


async def test_runaway_code_is_stopped_by_its_limits() -> None:
    with pytest.raises(EvaluatorError) as raised:
        await run("def evaluate(run, example):\n    while True:\n        pass\n", timeout=1)
    assert "CPU limit" in raised.value.public or "timed out" in raised.value.public
    with pytest.raises(EvaluatorError) as raised:
        await run("import time\ndef evaluate(run, example):\n    time.sleep(30)\n", timeout=1)
    assert "timed out" in raised.value.public


@pytest.mark.skipif(sys.platform != "linux", reason="address-space limits are enforced on Linux")
async def test_memory_hungry_code_is_stopped() -> None:
    with pytest.raises(EvaluatorError) as raised:
        await run(
            "def evaluate(run, example):\n    return {'n': len(bytearray(1024 ** 3))}\n",
            memory=128,
        )
    assert "memory" in raised.value.public


def require_resource_limit(name: str) -> None:
    resource = pytest.importorskip("resource", reason="POSIX resource limits are unavailable")
    if not hasattr(resource, name):
        pytest.skip(f"this platform does not expose {name}")


async def test_file_size_limit_stops_writes_at_the_kernel_boundary() -> None:
    require_resource_limit("RLIMIT_FSIZE")
    result = await run(
        "import os, resource\n"
        "def evaluate(run, example):\n"
        "    limits = resource.getrlimit(resource.RLIMIT_FSIZE)\n"
        "    error = None\n"
        "    try:\n"
        "        with open('bounded-file', 'wb') as output:\n"
        "            for _ in range(257):\n"
        "                output.write(b'x' * 65536)\n"
        "    except OSError as failure:\n"
        "        error = failure.errno\n"
        "    return {'limits': limits, 'error': error, 'size': os.stat('bounded-file').st_size}\n"
    )
    assert result["limits"] == [16 * 1024 * 1024] * 2
    assert result["error"] == errno.EFBIG
    assert result["size"] <= 16 * 1024 * 1024


async def test_open_file_limit_stops_descriptor_exhaustion() -> None:
    require_resource_limit("RLIMIT_NOFILE")
    result = await run(
        "import resource\n"
        "def evaluate(run, example):\n"
        "    files = []\n"
        "    error = None\n"
        "    try:\n"
        "        for index in range(80):\n"
        "            files.append(open(str(index), 'w'))\n"
        "    except OSError as failure:\n"
        "        error = failure.errno\n"
        "    return {'limits': resource.getrlimit(resource.RLIMIT_NOFILE),\n"
        "            'opened': len(files), 'error': error}\n"
    )
    assert result["limits"] == [64, 64]
    assert result["error"] == errno.EMFILE
    assert result["opened"] < 64


async def test_core_dumps_have_zero_soft_and_hard_limits() -> None:
    require_resource_limit("RLIMIT_CORE")
    result = await run(
        "import resource\n"
        "def evaluate(run, example):\n"
        "    return resource.getrlimit(resource.RLIMIT_CORE)\n"
    )
    assert result == [0, 0]


async def test_json_on_stdout_that_is_not_an_object_is_an_evaluator_error() -> None:
    with pytest.raises(EvaluatorError) as raised:
        await run(
            "import os\ndef evaluate(run, example):\n    os.write(1, b'[1]')\n    os._exit(0)\n"
        )
    assert raised.value.public == (
        "the code evaluator wrote something else than its result to stdout"
    )
