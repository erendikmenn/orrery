"""The OTLP mapping of a span, for the attributes this model declares.

Read from data-model 4.1, 4.2, 7 and 9, never from the product. The Vercel AI SDK's
`ai.*` attributes are what mapping rules 5 added. They rank last, so each source list
here also holds the higher sources the traffic sends beside them. An attribute a rule
reads but this file does not declare is refused rather than ignored: only `ai.*` names
the contract does not mention are declared to change nothing but the raw attributes.
Mapping rules 7 added the producer profiles of 4.2 rule 7: a span's row needs its
instrumentation scope, which an operation carries beside its fields.

The GenAI names a real exporter sends above the `ai.*` ones are declared too: the provider,
the messages, a tool call's arguments and result, the cache-write and reasoning counts and
the `invoke_agent` operation. Each is read from the same sections, in the rank they give.
"""

import math
from collections.abc import Iterable
from contextlib import suppress
from decimal import Decimal

from orrery_oracle.model.canonical import Json, loads
from orrery_oracle.model.usage import CLAUDE_CODE, CODEX, token_count

MODEL_CALLS = frozenset(
    {
        "ai.generateText.doGenerate",
        "ai.streamText.doStream",
        "ai.generateObject.doGenerate",
        "ai.streamObject.doStream",
    }
)
EMBEDDINGS = frozenset({"ai.embed.doEmbed", "ai.embedMany.doEmbed"})
TOOL_CALL = "ai.toolCall"

# Section 4.2 rule 3. `invoke_agent` also marks an agent, which section 4.1's metadata reads.
AGENT_OPERATION = "invoke_agent"
GEN_AI_OPERATIONS = {
    "chat": "llm",
    "text_completion": "llm",
    "generate_content": "llm",
    "embeddings": "embedding",
    "execute_tool": "tool",
    "retrieval": "retriever",
    AGENT_OPERATION: "chain",
    "create_agent": "chain",
    "invoke_workflow": "chain",
    "plan": "chain",
}

MODEL_SOURCES = ("gen_ai.response.model", "gen_ai.request.model")
MODEL_CALL_MODEL_SOURCES = ("ai.response.model", "ai.model.id")
PROVIDER_SOURCES = ("gen_ai.provider.name", "gen_ai.system")
MODEL_CALL_PROVIDER_SOURCES = ("ai.model.provider",)
# Section 4.1: the GenAI sources a real exporter sends, which rank above the `ai.*` ones.
# Messages become `{"messages": [...]}`. The sources ranked between these and the `ai.*`
# ones are not declared, so a span that sends one is refused, not misread.
INPUT_MESSAGES = "gen_ai.input.messages"
OUTPUT_MESSAGES = "gen_ai.output.messages"
MESSAGE_SOURCES = frozenset({INPUT_MESSAGES, OUTPUT_MESSAGES})
GEN_AI_INPUT_SOURCES = (INPUT_MESSAGES, "gen_ai.tool.call.arguments")
GEN_AI_OUTPUT_SOURCES = (OUTPUT_MESSAGES, "gen_ai.tool.call.result")
INPUT_SOURCES = ("ai.prompt.messages", "ai.prompt", "ai.toolCall.args", "ai.values", "ai.value")
OUTPUT_SOURCES = (
    "ai.response.text",
    "ai.response.object",
    "ai.response.toolCalls",
    "ai.toolCall.result",
)
KEPT_AS_TEXT = frozenset({"ai.response.text"})
METADATA_PREFIX = "ai.telemetry.metadata."
THREAD_KEYS = ("thread_id", "session_id", "conversation_id")
# Section 4.2 rule 7: Claude Code's row needs this scope and `span.type`.
CLAUDE_CODE_SCOPE = "com.anthropic.claude_code.tracing"
# Section 9: the names the profiles read, and a turn's repeat that is never read.
PROFILE_NAMES = (
    "span.type",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_creation_tokens",
    "ttft_ms",
    "codex.usage.total_tokens",
    "codex.usage.reasoning_output_tokens",
)
NEVER_READ_PREFIX = "codex.turn.token_usage."

DECLARED = frozenset(
    {
        "llm.cost.total",
        "langsmith.trace.session_id",
        "langsmith.span.kind",
        "session.id",
        "input.value",
        "input.mime_type",
        "output.value",
        "output.mime_type",
        "gen_ai.operation.name",
        "gen_ai.conversation.id",
        "gen_ai.response.time_to_first_chunk",
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.prompt_tokens",
        "gen_ai.usage.output_tokens",
        "llm.token_count.prompt",
        "gen_ai.usage.cache_read.input_tokens",
        "gen_ai.usage.cache_write.input_tokens",
        "gen_ai.usage.cache_creation.input_tokens",
        "gen_ai.usage.reasoning.output_tokens",
        *PROFILE_NAMES,
        *MODEL_SOURCES,
        *PROVIDER_SOURCES,
        *GEN_AI_INPUT_SOURCES,
        *GEN_AI_OUTPUT_SOURCES,
    }
)


def double(value: Json) -> Json:
    """An OTLP double as the attributes column holds it (data-model 4.1).

    Protobuf's JSON form spells 3.0 as a number either way; it stays a double.
    """
    number = float(str(value))
    if math.isnan(number):
        return "NaN"
    if math.isinf(number):
        return "Infinity" if number > 0 else "-Infinity"
    return number


def value_of(attribute: Json) -> Json:
    """One OTLP AnyValue as section 4.1's `attributes` column holds it."""
    if not isinstance(attribute, dict) or len(attribute) != 1:
        raise ValueError("outside declared OTLP attribute subset")
    ((kind, value),) = attribute.items()
    if kind in ("stringValue", "boolValue"):
        return value
    if kind == "intValue":
        return int(str(value))
    if kind == "doubleValue":
        return double(value)
    if kind == "arrayValue" and isinstance(value, dict):
        items = value.get("values", [])
        if isinstance(items, list):
            return [value_of(item) for item in items]
    raise ValueError("outside declared OTLP attribute subset")


def declare(attributes: Iterable[str]) -> None:
    for key in attributes:
        if key.startswith(NEVER_READ_PREFIX):
            continue
        if not key.startswith("ai.") and key not in DECLARED:
            raise ValueError("outside declared OTLP attribute subset: " + key)


def first_present(attributes: dict[str, Json], names: Iterable[str]) -> Json:
    """Section 4.1: a source whose value is null or an empty string counts as absent."""
    for name in names:
        value = attributes.get(name)
        if value is not None and value != "":
            return value
    return None


def is_model_call(attributes: dict[str, Json]) -> bool:
    return attributes.get("ai.operationId") in MODEL_CALLS


def is_embedding(attributes: dict[str, Json]) -> bool:
    return attributes.get("ai.operationId") in EMBEDDINGS


def producer(attributes: dict[str, Json], scope: str) -> str | None:
    """Section 4.2 rule 7: the producer profile row a span matches, if any."""
    if scope == CLAUDE_CODE_SCOPE and attributes.get("span.type") == "llm_request":
        return CLAUDE_CODE
    if token_count(attributes.get("codex.usage.total_tokens")) is not None:
        return CODEX
    return None


def is_agent(attributes: dict[str, Json]) -> bool:
    """Section 4.2 rule 3: `invoke_agent` is an agent, like OpenInference `AGENT`.

    Whether the mark stays when rule 1 types the span first, the contract does not say.
    """
    if attributes.get("gen_ai.operation.name") != AGENT_OPERATION:
        return False
    if isinstance(attributes.get("langsmith.span.kind"), str):
        raise ValueError("outside declared OTLP attribute subset: invoke_agent typed by rule 1")
    return True


def run_type(attributes: dict[str, Json], scope: str = "") -> str:
    """Section 4.2: the first rule that applies wins."""
    is_agent(attributes)
    explicit = attributes.get("langsmith.span.kind")
    if isinstance(explicit, str):
        return explicit
    operation = attributes.get("gen_ai.operation.name")
    if isinstance(operation, str) and operation in GEN_AI_OPERATIONS:
        return GEN_AI_OPERATIONS[operation]
    if is_model_call(attributes):
        return "llm"
    if is_embedding(attributes):
        return "embedding"
    if attributes.get("ai.operationId") == TOOL_CALL:
        return "tool"
    if isinstance(attributes.get("ai.operationId"), str) and attributes["ai.operationId"]:
        return "chain"
    if producer(attributes, scope) is not None:
        return "llm"
    return "chain"


def model(attributes: dict[str, Json]) -> Json:
    sources = MODEL_SOURCES + (MODEL_CALL_MODEL_SOURCES if is_model_call(attributes) else ())
    return first_present(attributes, sources)


def provider(attributes: dict[str, Json]) -> Json:
    sources = PROVIDER_SOURCES + (MODEL_CALL_PROVIDER_SOURCES if is_model_call(attributes) else ())
    return first_present(attributes, sources)


def metadata(attributes: dict[str, Json]) -> dict[str, Json]:
    """Section 4.1: the assembled metadata, with the model's keys unless they were sent, and
    an agent's `ls_agent`. "Unless sent" is said of the model's keys only, so a sent
    `ls_agent` on an agent is refused rather than ranked."""
    assembled = {
        key.removeprefix(METADATA_PREFIX): value
        for key, value in attributes.items()
        if key.startswith(METADATA_PREFIX)
    }
    name = model(attributes)
    if name is not None:
        assembled.setdefault("ls_model_name", name)
        vendor = provider(attributes)
        if vendor is not None:
            assembled.setdefault("ls_provider", vendor)
    if is_agent(attributes):
        if "ls_agent" in assembled:
            raise ValueError("outside declared OTLP attribute subset: ls_agent sent by an agent")
        assembled["ls_agent"] = "true"
    return assembled


def thread_text(value: Json) -> str | None:
    """Section 7: strings, numbers in decimal; anything else tries the next key."""
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value)
    if isinstance(value, str) and value and len(value.encode()) <= 1024:
        return value
    return None


def thread_id(attributes: dict[str, Json], assembled: dict[str, Json]) -> str | None:
    for value in (
        attributes.get("session.id"),
        attributes.get("gen_ai.conversation.id"),
        *(assembled.get(key) for key in THREAD_KEYS),
    ):
        text = thread_text(value)
        if text is not None:
            return text
    return None


def wrapped(value: Json, name: str) -> dict[str, Json]:
    """Section 4.1: JSON text is parsed, then the three shapes a payload can take."""
    if isinstance(value, str):
        with suppress(ValueError):
            value = loads(value)
    if isinstance(value, dict):
        return value
    if (
        isinstance(value, list)
        and value
        and all(isinstance(item, dict) and "role" in item for item in value)
    ):
        return {"messages": value}
    return {name: value}


def messages(value: Json, source: str) -> dict[str, Json]:
    """Section 4.1: GenAI messages, JSON text holding a list, are `{"messages": [...]}`.

    The source's own arrow names that shape, so it holds for an empty list too. Anything
    else is a shape the contract gives no answer for.
    """
    parsed: Json = None
    if isinstance(value, str):
        with suppress(ValueError):
            parsed = loads(value)
    if not isinstance(parsed, list):
        raise ValueError(f"outside declared OTLP attribute subset: {source} that is not a list")
    return {"messages": parsed}


def payload(attributes: dict[str, Json], sources: tuple[str, ...], name: str) -> Json:
    for source in sources:
        value = first_present(attributes, (source,))
        if value is None:
            continue
        if source in MESSAGE_SOURCES:
            return messages(value, source)
        return {name: value} if source in KEPT_AS_TEXT else wrapped(value, name)
    return None


def inputs(attributes: dict[str, Json]) -> Json:
    return payload(attributes, GEN_AI_INPUT_SOURCES + INPUT_SOURCES, "input")


def outputs(attributes: dict[str, Json]) -> Json:
    return payload(attributes, GEN_AI_OUTPUT_SOURCES + OUTPUT_SOURCES, "output")


def _offset_us(value: Json, unit_us: int) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int | float | Decimal):
        return None
    offset = Decimal(str(value)) * unit_us
    if offset != offset.to_integral_value():
        # The contract gives no rounding below a microsecond, and this must not pick one.
        raise ValueError("outside declared OTLP attribute subset: sub-microsecond first chunk")
    return int(offset)


def first_token_time(attributes: dict[str, Json], start_us: int, scope: str = "") -> int | None:
    """Section 4.1: the start plus seconds, else plus the SDK's milliseconds, else, on a
    Claude Code span of 4.2 rule 7, plus `ttft_ms` milliseconds."""
    claude = producer(attributes, scope) == CLAUDE_CODE
    for name, unit_us in (
        ("gen_ai.response.time_to_first_chunk", 1_000_000),
        ("ai.response.msToFirstChunk", 1_000),
        *((("ttft_ms", 1_000),) if claude else ()),
    ):
        offset = _offset_us(attributes.get(name), unit_us)
        if offset is not None:
            return start_us + offset
    return None
