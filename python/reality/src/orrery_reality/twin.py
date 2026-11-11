"""A scenario's mock twin: the same work, written the way the existing tests assume it.

The twin answers "what did our fixtures think this would look like?", so it must
not learn from a real run. Every constant is read from the fixture that owns it,
at import time, and every oracle operation comes from `TracingMachine` itself.
What a twin knows about a scenario is the scenario's definition: its prompt, its
files and its tools. Nothing here may be changed to match a real result; a mock
that turns out to be wrong is a finding, listed as such in the report.

| Twin | Fixture it uses | Stands in for channel |
| --- | --- | --- |
| `e2e-langsmith` | `python/e2e/tests/test_langsmith_tracing.py` | `langsmith` |
| `oracle-multipart` | `python/oracle/live` `TracingMachine` | `langsmith` |
| `e2e-otlp` | `python/e2e/tests/test_otlp.py` | `otel` |
| `oracle-otlp` | `python/oracle/live` `TracingMachine` | `otel` |
| `lab-raw-otel` | `python/lab/orrery_lab/applications.py` `raw_app` | `native` |
"""

import ast
import json
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from uuid import uuid4, uuid5

import langsmith
from langsmith import traceable, tracing_context
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.trace import Status, StatusCode
from orrery_oracle_live.drivers import Driver
from orrery_oracle_live.machine import TracingMachine

from orrery_e2e import otlp, realistic
from orrery_oracle.model.canonical import Json

from .budget import ROOT
from .scenario import SCENARIOS, Scenario, Step

E2E_TRACING = ROOT / "python/e2e/tests/test_langsmith_tracing.py"
E2E_OTLP = ROOT / "python/e2e/tests/test_otlp.py"
LAB_APPS = ROOT / "python/lab/orrery_lab/applications.py"
E2E_REALISTIC = "python/e2e/tests/test_realistic_traffic.py"


def fixture_constant(path: Path, name: str) -> Any:
    """A literal module constant of a test file, read without importing that test."""
    for node in ast.parse(path.read_text(encoding="utf-8")).body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return ast.literal_eval(node.value)
    raise KeyError(f"{name} is not a literal constant of {path}")


USAGE = fixture_constant(E2E_TRACING, "USAGE")
MESSAGES = fixture_constant(E2E_OTLP, "MESSAGES")
ANSWER = fixture_constant(E2E_OTLP, "ANSWER")
ORDERS = fixture_constant(LAB_APPS, "ORDERS")
# trace_agent in test_otlp.py sets these on its chat span as plain literals.
E2E_CHAT_TOKENS = (7, 2)
E2E_MODEL = "fake-model"
E2E_PROVIDER = "fake"
E2E_TOOL_ERROR = "not found"
LAB_TOOL_ERROR = "scripted lab tool failure"


STEPS = {name: scenario.steps for name, scenario in SCENARIOS.items()}


def tool_result(scenario: Scenario, step: Step) -> str:
    """What a fixture assumes a tool returns: the file itself, or a bare ok."""
    return scenario.files.get(step.target, "ok")


@dataclass(frozen=True)
class Target:
    """Where a twin sends: the recorder's URL, so its bytes are ledgered like a real run's."""

    url: str
    workspace: str
    project: str
    project_id: str
    ledger: Path


def e2e_langsmith(scenario: Scenario, target: Target) -> None:
    """`pipeline` and `fake_llm` of the tracing tests, with one more step per tool."""
    client = langsmith.Client(
        api_url=target.url + "/langsmith", api_key=None, workspace_id=target.workspace
    )

    @traceable(run_type="llm", name="fake-llm")
    def fake_llm(prompt: str) -> dict[str, Any]:
        return {"text": f"echo {prompt}", "usage_metadata": USAGE}

    def call_tool(step: Step) -> str:
        def body(term: str) -> dict[str, Any]:
            if step.fails:
                raise ValueError(E2E_TOOL_ERROR)
            return {"output": tool_result(scenario, step)}

        try:
            return str(traceable(run_type="tool", name=step.tool)(body)(step.target)["output"])
        except ValueError as error:
            return str(error)

    @traceable(name="pipeline")
    def pipeline(question: str) -> str:
        answer: str = fake_llm(question)["text"]
        for step in STEPS[scenario.name]:
            answer = fake_llm(call_tool(step))["text"]
        return answer

    with tracing_context(enabled=True, client=client, project_name=target.project):
        pipeline(scenario.prompt)
    client.flush()
    client.cleanup()


def _with_text(template: str, text: str) -> str:
    """The test's message JSON with its one text part replaced."""
    messages = json.loads(template)
    messages[0]["parts"][0]["content"] = text
    return json.dumps(messages, separators=(",", ":"))


def _exporter(target: Target) -> OTLPSpanExporter:
    headers = {"Langsmith-Project": target.project, "x-workspace-id": target.workspace}
    return OTLPSpanExporter(endpoint=target.url + "/v1/traces", headers=headers)


def e2e_otlp(scenario: Scenario, target: Target) -> None:
    """`trace_agent` of the OTLP tests: agent, chat and execute_tool spans, in that shape."""
    provider, _ = otlp.provider(_exporter(target), "reality-twin")
    tracer = provider.get_tracer("orrery-e2e")

    def chat(text: str) -> None:
        with tracer.start_as_current_span(f"chat {E2E_MODEL}") as span:
            span.set_attribute("gen_ai.operation.name", "chat")
            span.set_attribute("gen_ai.request.model", E2E_MODEL)
            span.set_attribute("gen_ai.provider.name", E2E_PROVIDER)
            span.set_attribute("gen_ai.usage.input_tokens", E2E_CHAT_TOKENS[0])
            span.set_attribute("gen_ai.usage.output_tokens", E2E_CHAT_TOKENS[1])
            span.set_attribute("gen_ai.input.messages", _with_text(MESSAGES, text))
            span.set_attribute("gen_ai.output.messages", ANSWER)

    with tracer.start_as_current_span("invoke_agent helper") as agent:
        agent.set_attribute("gen_ai.operation.name", "invoke_agent")
        agent.set_attribute("gen_ai.conversation.id", f"conv-{scenario.name}")
        chat(scenario.prompt)
        for step in STEPS[scenario.name]:
            with tracer.start_as_current_span(f"execute_tool {step.tool}") as tool:
                tool.set_attribute("gen_ai.operation.name", "execute_tool")
                tool.set_attribute("gen_ai.tool.call.arguments", json.dumps({"term": step.target}))
                if step.fails:
                    tool.record_exception(ValueError(E2E_TOOL_ERROR))
                    tool.set_status(Status(StatusCode.ERROR))
                else:
                    tool.set_attribute("gen_ai.tool.call.result", tool_result(scenario, step))
            chat(tool_result(scenario, step) if not step.fails else E2E_TOOL_ERROR)
    provider.shutdown()


class Generator:
    """`TracingMachine`'s wire builders, without Hypothesis choosing the actions."""

    fields = TracingMachine.fields
    request = TracingMachine.request

    def __init__(self, workspace: str, project_id: str) -> None:
        self.campaign = SimpleNamespace(projects=[project_id], workspaces=[workspace])
        self.workspaces, self.projects = [workspace], [project_id]
        namespace = uuid4()
        self.anchor = time.time_ns() // 1000 - 1_000_000
        self.ids = [uuid5(namespace, str(index)) for index in range(3)]
        self.otel_trace = uuid5(namespace, "otel")


# The machine has three run slots, and its variants name what it can send: 0 plain,
# 4 is 65,536 ASCII characters, 5 is 35,000 two-byte ones, 7 carries an error and 8
# usage. Slot 0 is the root and carries the thread, as a session would.
# A plan names what the generator can say about a piece of work: two model calls, a big
# payload, or a root and a child that were posted and never ended.
ORACLE_PLANS: dict[str, tuple[tuple[int, str, int], ...]] = {
    "two-calls": (
        (0, "post", 0),
        (1, "post", 8),
        (1, "end", 8),
        (2, "post", 0),
        (2, "end", 0),
        (0, "end", 0),
    ),
    "big-output": (
        (0, "post", 0),
        (1, "post", 0),
        (1, "end", 4),
        (2, "post", 0),
        (2, "end", 7),
        (0, "end", 5),
    ),
    "open": (
        (0, "post", 0),
        (1, "post", 8),
        (1, "end", 8),
        (2, "post", 0),
    ),
}


def oracle_actions(scenario: str, transport: str) -> list[dict[str, Json]]:
    """The actions `TracingMachine.deliver` would record for this plan."""
    return [
        {
            "action": "deliver",
            "slot": slot,
            "workspace": 0,
            "kind": kind,
            "transport": transport,
            "variant": variant,
            "skew": 0,
            "paired": False,
            "thread": slot == 0,
        }
        for slot, kind, variant in ORACLE_PLANS[SCENARIOS[scenario].mock_plan]
    ]


def _oracle(transport: str) -> Callable[[Scenario, Target], None]:
    def send(scenario: Scenario, target: Target) -> None:
        generator = Generator(target.workspace, target.project_id)
        driver = Driver(target.url, target.ledger.with_suffix(".driver.jsonl"), scenario.name)
        try:
            for action in oracle_actions(scenario.name, transport):
                request, workspace = generator.request(action)  # type: ignore[misc]
                driver.send(request, workspace)
        finally:
            driver.close()

    return send


def lab_raw_otel(scenario: Scenario, target: Target) -> None:
    """`raw_app` of the lab: explicit GenAI attributes, one chat, one scripted tool failure.

    The lab reaches a provider through its gateway. A twin has no provider, so the
    answer is the order's status and the usage is the tests' own pair of numbers.
    """
    provider, _ = otlp.provider(_exporter(target), "reality-twin-lab")
    tracer = provider.get_tracer("lab-genai")
    order, (status, total) = next(iter(ORDERS.items()))
    fact = f"Order {order} is {status}. Its total is {total} dollars."
    with tracer.start_as_current_span(
        "raw-agent", attributes={"gen_ai.operation.name": "invoke_agent"}
    ):
        for step in STEPS[scenario.name]:
            if step.fails:
                continue
            with tracer.start_as_current_span(
                "lookup",
                attributes={
                    "gen_ai.operation.name": "execute_tool",
                    "gen_ai.tool.name": step.tool,
                    "input.value": step.target,
                    "output.value": tool_result(scenario, step),
                },
            ):
                pass
        with tracer.start_as_current_span(
            "chat",
            attributes={
                "gen_ai.operation.name": "chat",
                "gen_ai.request.model": E2E_MODEL,
                "gen_ai.input.messages": json.dumps(
                    [{"role": "user", "parts": [{"type": "text", "content": fact}]}]
                ),
            },
        ) as span:
            span.set_attribute("gen_ai.usage.input_tokens", E2E_CHAT_TOKENS[0])
            span.set_attribute("gen_ai.usage.output_tokens", E2E_CHAT_TOKENS[1])
            span.set_attribute(
                "gen_ai.output.messages",
                json.dumps([{"role": "assistant", "parts": [{"type": "text", "content": status}]}]),
            )
        try:
            with tracer.start_as_current_span("expected-tool-error"):
                raise ValueError(LAB_TOOL_ERROR)
        except ValueError:
            pass
    provider.shutdown()


def recorded_tools(scenario: Scenario) -> list[realistic.Tool]:
    """A scenario's steps as tools that printed what real tools print."""
    return [
        realistic.Tool(
            step.tool,
            {"target": step.target},
            realistic.FAILED_READ if step.fails else tool_result(scenario, step),
            step.fails,
        )
        for step in scenario.steps
    ]


def e2e_langsmith_recorded(shape: realistic.Shape) -> Callable[[Scenario, Target], None]:
    """`test_realistic_traffic.py`: the same work with the shape of a recorded run."""

    def send(scenario: Scenario, target: Target) -> None:
        client = langsmith.Client(
            api_url=target.url + "/langsmith", api_key=None, workspace_id=target.workspace
        )
        realistic.send_langsmith(
            client, target.project, scenario.prompt, recorded_tools(scenario), shape=shape
        )
        client.flush()
        client.cleanup()

    return send


def e2e_otlp_recorded(shape: realistic.Shape) -> Callable[[Scenario, Target], None]:
    """The OTel half of `test_realistic_traffic.py`."""

    def send(scenario: Scenario, target: Target) -> None:
        realistic.send_otel(
            _exporter(target),
            target.project_id,
            scenario.prompt,
            recorded_tools(scenario),
            shape=shape,
        )

    return send


@dataclass(frozen=True)
class Twin:
    name: str
    channel: str
    fixture: str
    send: Callable[[Scenario, Target], None]


TWINS = (
    Twin("e2e-langsmith", "langsmith", str(E2E_TRACING.relative_to(ROOT)), e2e_langsmith),
    Twin("oracle-multipart", "langsmith", "python/oracle/live machine.py", _oracle("zstd")),
    Twin("e2e-otlp", "otel", str(E2E_OTLP.relative_to(ROOT)), e2e_otlp),
    Twin("oracle-otlp", "otel", "python/oracle/live machine.py", _oracle("otlp-protobuf")),
    Twin("lab-raw-otel", "native", str(LAB_APPS.relative_to(ROOT)), lab_raw_otel),
)
# Made after the campaign's first comparison, to answer its findings. They do not replace
# the frozen twins, whose differences stay on the record as what the old fixtures assumed.
IMPROVED_TWINS = (
    Twin(
        "recorded-langsmith", "langsmith", E2E_REALISTIC, e2e_langsmith_recorded(realistic.CLAUDE)
    ),
    Twin("recorded-otlp", "otel", E2E_REALISTIC, e2e_otlp_recorded(realistic.CLAUDE)),
    Twin(
        "recorded-codex-langsmith",
        "langsmith",
        E2E_REALISTIC,
        e2e_langsmith_recorded(realistic.CODEX),
    ),
    Twin("recorded-codex-otlp", "otel", E2E_REALISTIC, e2e_otlp_recorded(realistic.CODEX)),
)
