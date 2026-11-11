"""Each expectation is written out from data-model 4.1, 4.2, 7 and 9, never from a run."""

import pytest
from orrery_oracle_live import span_mapping as mapping

from orrery_oracle.model.usage import otel_usage


@pytest.mark.parametrize(
    ("operation", "expected"),
    [
        ("ai.generateText.doGenerate", "llm"),
        ("ai.streamText.doStream", "llm"),
        ("ai.generateObject.doGenerate", "llm"),
        ("ai.streamObject.doStream", "llm"),
        ("ai.embed.doEmbed", "embedding"),
        ("ai.embedMany.doEmbed", "embedding"),
        ("ai.toolCall", "tool"),
        ("ai.generateText", "chain"),
        ("ai.streamText", "chain"),
        ("ai.embed", "chain"),
        ("ai.somethingNew", "chain"),
    ],
)
def test_rule_six_names_a_run_type_for_each_operation(operation, expected):
    assert mapping.run_type({"ai.operationId": operation}) == expected


def test_earlier_run_type_rules_win_and_other_operations_fall_through():
    call = {"ai.operationId": "ai.embed.doEmbed"}
    assert mapping.run_type({**call, "langsmith.span.kind": "retriever"}) == "retriever"
    assert mapping.run_type({**call, "gen_ai.operation.name": "chat"}) == "llm"
    assert mapping.run_type({**call, "gen_ai.operation.name": "other"}) == "embedding"
    assert mapping.run_type({}) == "chain"
    model_call = {"ai.operationId": "ai.generateText.doGenerate"}
    assert mapping.run_type({**model_call, "gen_ai.operation.name": "embeddings"}) == "embedding"
    assert mapping.run_type({**model_call, "gen_ai.operation.name": "execute_tool"}) == "tool"


def test_invoke_agent_is_a_chain_that_marks_an_agent_in_the_metadata():
    agent = {"gen_ai.operation.name": "invoke_agent"}
    assert mapping.run_type(agent) == "chain"
    assert mapping.metadata(agent) == {"ls_agent": "true"}
    named = {**agent, "gen_ai.request.model": "m", "gen_ai.provider.name": "p"}
    assert mapping.metadata(named) == {"ls_model_name": "m", "ls_provider": "p", "ls_agent": "true"}
    # Rule 3 comes before rule 6, so an `ai.operationId` does not take the mark away.
    assert mapping.run_type({**agent, "ai.operationId": "ai.generateText.doGenerate"}) == "chain"
    assert mapping.metadata({"gen_ai.operation.name": "execute_tool"}) == {}


def test_an_agent_the_contract_gives_no_answer_for_is_refused():
    agent = {"gen_ai.operation.name": "invoke_agent"}
    # Rule 1 types it first: whether the agent mark stays is not said.
    with pytest.raises(ValueError, match="invoke_agent typed by rule 1"):
        mapping.run_type({**agent, "langsmith.span.kind": "llm"})
    # "Unless sent" is said of the model's keys, not of `ls_agent`.
    with pytest.raises(ValueError, match="ls_agent sent by an agent"):
        mapping.metadata({**agent, "ai.telemetry.metadata.ls_agent": "false"})


def test_the_genai_provider_name_ranks_above_the_system():
    both = {"gen_ai.provider.name": "anthropic", "gen_ai.system": "system"}
    assert mapping.provider(both) == "anthropic"
    assert mapping.provider({**both, "gen_ai.provider.name": ""}) == "system"
    call = {"ai.operationId": "ai.generateText.doGenerate", "ai.model.provider": "vendor"}
    assert mapping.provider({**call, "gen_ai.provider.name": "anthropic"}) == "anthropic"


def test_genai_messages_are_a_list_of_messages_even_an_empty_one():
    assert mapping.inputs({"gen_ai.input.messages": '[{"role":"user","content":"hi"}]'}) == {
        "messages": [{"role": "user", "content": "hi"}]
    }
    assert mapping.inputs({"gen_ai.input.messages": "[]"}) == {"messages": []}
    assert mapping.outputs({"gen_ai.output.messages": '[{"role":"assistant"}]'}) == {
        "messages": [{"role": "assistant"}]
    }
    assert mapping.inputs({"gen_ai.input.messages": ""}) is None


@pytest.mark.parametrize("text", ['{"role":"user"}', '"text"', "not json"])
def test_genai_messages_that_are_not_a_list_are_refused(text):
    with pytest.raises(ValueError, match=r"gen_ai\.input\.messages"):
        mapping.inputs({"gen_ai.input.messages": text})


def test_genai_sources_rank_above_the_ai_ones_in_contract_order():
    attributes = {
        "gen_ai.input.messages": '[{"role":"user"}]',
        "gen_ai.tool.call.arguments": '{"path":"a.py"}',
        "ai.prompt": '{"from":"ai"}',
    }
    assert mapping.inputs(attributes) == {"messages": [{"role": "user"}]}
    del attributes["gen_ai.input.messages"]
    assert mapping.inputs(attributes) == {"path": "a.py"}
    results = {
        "gen_ai.output.messages": '[{"role":"assistant"}]',
        "gen_ai.tool.call.result": "5\n",
        "ai.response.text": "ai",
    }
    assert mapping.outputs(results) == {"messages": [{"role": "assistant"}]}
    del results["gen_ai.output.messages"]
    # Data-model 4.1: JSON text is parsed, so a tool that printed `5` reads back as 5.
    assert mapping.outputs(results) == {"output": 5}
    assert mapping.outputs({**results, "gen_ai.tool.call.result": "done"}) == {"output": "done"}


def test_the_genai_names_real_exporters_send_are_declared_and_the_rest_refused():
    mapping.declare(
        [
            "gen_ai.provider.name",
            "gen_ai.input.messages",
            "gen_ai.output.messages",
            "gen_ai.tool.call.arguments",
            "gen_ai.tool.call.result",
            "gen_ai.usage.cache_creation.input_tokens",
            "gen_ai.usage.reasoning.output_tokens",
        ]
    )
    # Ranked between the messages and the tool call: read by a rule, and not modelled here.
    for name in ("gen_ai.system_instructions", "gen_ai.prompt", "traceloop.entity.input"):
        with pytest.raises(ValueError, match=name):
            mapping.declare([name])


def test_model_sources_rank_and_read_ai_names_on_model_calls_only():
    call = {"ai.operationId": "ai.generateText.doGenerate"}
    ai = {"ai.response.model": "response", "ai.model.id": "id", "ai.model.provider": "vendor"}
    assert mapping.model({**call, **ai}) == "response"
    assert mapping.model({**call, **ai, "ai.response.model": ""}) == "id"
    assert mapping.model({**call, **ai, "gen_ai.request.model": "request"}) == "request"
    assert mapping.provider({**call, **ai}) == "vendor"
    assert mapping.provider({**call, **ai, "gen_ai.system": "system"}) == "system"
    for operation in ("ai.generateText", "ai.embed.doEmbed", "ai.toolCall"):
        wrapper = {"ai.operationId": operation, **ai}
        assert mapping.model(wrapper) is None
        assert mapping.provider(wrapper) is None


def test_metadata_takes_the_sdk_keys_and_adds_the_model_unless_sent():
    assert mapping.metadata({"ai.telemetry.metadata.team": "lab", "ai.model.id": "x"}) == {
        "team": "lab"
    }
    call = {"ai.operationId": "ai.streamText.doStream", "ai.model.id": "m"}
    assert mapping.metadata(call) == {"ls_model_name": "m"}
    assert mapping.metadata({**call, "ai.model.provider": "p"}) == {
        "ls_model_name": "m",
        "ls_provider": "p",
    }
    # A provider alone adds nothing: section 4.1 adds it with the model.
    assert mapping.metadata({"gen_ai.system": "s"}) == {}
    assert mapping.metadata({**call, "ai.model.id": "", "ai.model.provider": "p"}) == {}
    sent = {**call, "ai.telemetry.metadata.ls_model_name": "sent"}
    assert mapping.metadata(sent) == {"ls_model_name": "sent"}
    assert mapping.model(sent) == "m"


@pytest.mark.parametrize(
    ("attributes", "expected"),
    [
        ({"session.id": "s", "gen_ai.conversation.id": "c"}, "s"),
        ({"gen_ai.conversation.id": "c", "ai.telemetry.metadata.thread_id": "t"}, "c"),
        ({"ai.telemetry.metadata.conversation_id": "x"}, "x"),
        ({"ai.telemetry.metadata.thread_id": 7}, "7"),
        ({"ai.telemetry.metadata.thread_id": True}, None),
        ({"ai.telemetry.metadata.thread_id": ["a"]}, None),
        ({"ai.telemetry.metadata.thread_id": ""}, None),
        ({"ai.telemetry.metadata.thread_id": "t" * 1025}, None),
        ({"ai.telemetry.metadata.thread_id": "t" * 1024}, "t" * 1024),
        ({"ai.telemetry.metadata.thread_id": "é" * 512}, "é" * 512),
        ({"ai.telemetry.metadata.thread_id": "é" * 512 + "t"}, None),
        ({"ai.telemetry.metadata.thread_id": "", "ai.telemetry.metadata.session_id": "s"}, "s"),
    ],
)
def test_thread_ids_of_section_seven(attributes, expected):
    assert mapping.thread_id(attributes, mapping.metadata(attributes)) == expected


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        ('{"a":1}', {"a": 1}),
        ("{}", {}),
        ('[{"role":"user"}]', {"messages": [{"role": "user"}]}),
        ('[{"role":"user"},1]', {"input": [{"role": "user"}, 1]}),
        ('[{"a":1}]', {"input": [{"a": 1}]}),
        ("[]", {"input": []}),
        ('"quoted"', {"input": "quoted"}),
        ("7", {"input": 7}),
        ("not json", {"input": "not json"}),
    ],
)
def test_payload_shapes_of_a_json_text_source(text, expected):
    assert mapping.inputs({"ai.prompt": text}) == expected


def test_input_sources_rank_in_contract_order_and_skip_empty_text():
    order = ("ai.prompt.messages", "ai.prompt", "ai.toolCall.args", "ai.values", "ai.value")
    attributes = {name: '{"from":"' + name + '"}' for name in order}
    for name in order:
        assert mapping.inputs(attributes) == {"from": name}
        attributes[name] = ""
    assert mapping.inputs(attributes) is None


def test_output_sources_rank_and_response_text_is_kept_as_text():
    attributes = {
        "ai.response.text": '{"kept":1}',
        "ai.response.object": '{"object":1}',
        "ai.response.toolCalls": '[{"toolName":"t"}]',
        "ai.toolCall.result": '"done"',
    }
    assert mapping.outputs(attributes) == {"output": '{"kept":1}'}
    del attributes["ai.response.text"]
    assert mapping.outputs(attributes) == {"object": 1}
    del attributes["ai.response.object"]
    assert mapping.outputs(attributes) == {"output": [{"toolName": "t"}]}
    del attributes["ai.response.toolCalls"]
    assert mapping.outputs(attributes) == {"output": "done"}


def test_an_array_attribute_is_a_value_not_json_text():
    assert mapping.inputs({"ai.values": ["one two"]}) == {"input": ["one two"]}


def test_first_token_time_prefers_seconds_and_keeps_zero():
    assert mapping.first_token_time({"ai.response.msToFirstChunk": 12.5}, 1_000) == 13_500
    assert mapping.first_token_time({"ai.response.msToFirstChunk": 0}, 1_000) == 1_000
    both = {"ai.response.msToFirstChunk": 3, "gen_ai.response.time_to_first_chunk": 0.5}
    assert mapping.first_token_time(both, 1_000) == 501_000
    assert mapping.first_token_time({}, 1_000) is None


def test_a_first_chunk_below_a_microsecond_is_refused_not_rounded():
    with pytest.raises(ValueError, match="sub-microsecond"):
        mapping.first_token_time({"ai.response.msToFirstChunk": 4.3777919999999995}, 1_000)


def test_ai_usage_tokens_are_the_last_input_source_of_an_embedding_only():
    attributes = {"ai.usage.tokens": 3.0, "ai.usage.inputTokens": 9}
    assert otel_usage(attributes) == {}
    assert otel_usage(attributes, embedding=True) == {
        "prompt_tokens": 3,
        "usage_details": {"input_tokens": 3},
    }
    ranked = otel_usage({**attributes, "llm.token_count.prompt": 8}, embedding=True)
    assert ranked["prompt_tokens"] == 8
    fallback = {**attributes, "langfuse.observation.usage_details": '{"input":7}'}
    assert otel_usage(fallback, embedding=True)["prompt_tokens"] == 3


# Data-model 4.2 rule 7 and section 9, mapping rules 7: the producer profiles.
CLAUDE_SCOPE = "com.anthropic.claude_code.tracing"


def claude_call(**changes):
    attributes = {
        "span.type": "llm_request",
        "input_tokens": 4,
        "cache_read_tokens": 3_484,
        "cache_creation_tokens": 9_325,
        "output_tokens": 300,
    }
    attributes.update(changes)
    return {key: value for key, value in attributes.items() if value is not None}


def test_rule_seven_makes_a_producer_row_that_no_earlier_rule_typed_a_model_call():
    assert mapping.run_type(claude_call(), CLAUDE_SCOPE) == "llm"
    assert mapping.run_type({"codex.usage.total_tokens": 17_912}) == "llm"
    assert mapping.run_type({"codex.usage.total_tokens": 0}) == "llm"
    # `span.type` is a generic name: the row needs Claude Code's scope too.
    for scope in ("", "claude_code", "com.example.tracing"):
        assert mapping.run_type(claude_call(), scope) == "chain"
    assert mapping.run_type({"span.type": "tool"}, CLAUDE_SCOPE) == "chain"
    # "Holds a count" is section 9's count.
    for not_a_count in (-1, "17912", 1.5, True):
        assert mapping.run_type({"codex.usage.total_tokens": not_a_count}) == "chain"
    # Earlier rules win, an `ai.operationId` that rule 6 answers with `chain` too.
    tool = {**claude_call(), "gen_ai.operation.name": "execute_tool"}
    assert mapping.run_type(tool, CLAUDE_SCOPE) == "tool"
    wrapper = {"codex.usage.total_tokens": 9, "ai.operationId": "ai.generateText"}
    assert mapping.run_type(wrapper) == "chain"


def test_usage_or_a_model_alone_never_makes_a_model_call():
    wrapper = {
        "gen_ai.usage.input_tokens": 208,
        "gen_ai.usage.output_tokens": 31,
        "gen_ai.request.model": "gpt-4o-mini",
        "gen_ai.system": "openai",
    }
    assert mapping.run_type(wrapper) == "chain"
    assert mapping.run_type(wrapper, CLAUDE_SCOPE) == "chain"


def test_claude_input_is_the_sum_of_its_three_counts_only_when_each_is_one():
    assert otel_usage(claude_call(), producer="claude_code") == {
        "prompt_tokens": 12_813,
        "completion_tokens": 300,
        "total_tokens": 13_113,
        "usage_details": {
            "input_tokens": 12_813,
            "output_tokens": 300,
            "total_tokens": 13_113,
            "input_token_details": {"cache_read": 3_484, "cache_creation": 9_325},
        },
    }
    # The producer sends a cache count of 0 as 0: zero is a count.
    assert (
        otel_usage(claude_call(cache_read_tokens=0), producer="claude_code")["prompt_tokens"]
        == 9_329
    )
    # An absent or invalid part leaves the input unknown, and the valid counts remain.
    for part, value in (
        ("input_tokens", None),
        ("cache_read_tokens", -1),
        ("cache_creation_tokens", "9325"),
    ):
        usage = otel_usage(claude_call(**{part: value}), producer="claude_code")
        assert "prompt_tokens" not in usage
        assert "total_tokens" not in usage
        assert usage["completion_tokens"] == 300
        details = usage["usage_details"]["input_token_details"]
        assert part == "cache_read_tokens" or details["cache_read"] == 3_484
        assert part == "cache_creation_tokens" or details["cache_creation"] == 9_325
    # A sum past 2^64-1 is absent too.
    huge = claude_call(input_tokens=2**63, cache_read_tokens=2**63, cache_creation_tokens=1)
    assert "prompt_tokens" not in otel_usage(huge, producer="claude_code")
    # The names above rank first, and without a producer the names read nothing.
    standard = claude_call(**{"gen_ai.usage.input_tokens": 7})
    assert otel_usage(standard, producer="claude_code")["prompt_tokens"] == 7
    assert otel_usage(claude_call()) == {}


def test_codex_reads_its_reasoning_detail_after_the_standard_names():
    attributes = {
        "gen_ai.usage.input_tokens": 18_106,
        "gen_ai.usage.output_tokens": 129,
        "codex.usage.reasoning_output_tokens": 108,
        "codex.usage.total_tokens": 18_235,
    }
    usage = otel_usage(attributes, producer="codex")
    assert usage["usage_details"]["output_token_details"] == {"reasoning": 108}
    assert usage["total_tokens"] == 18_106 + 129
    standard = {**attributes, "gen_ai.usage.reasoning.output_tokens": 5}
    assert otel_usage(standard, producer="codex")["usage_details"]["output_token_details"] == {
        "reasoning": 5
    }
    assert "output_token_details" not in otel_usage(attributes)["usage_details"]


def test_claude_first_token_time_is_the_start_plus_ttft_ms_ranked_last():
    call = claude_call(ttft_ms=662)
    assert mapping.first_token_time(call, 1_000, CLAUDE_SCOPE) == 663_000
    assert mapping.first_token_time(call, 1_000) is None
    seconds = {**call, "gen_ai.response.time_to_first_chunk": 0.5}
    assert mapping.first_token_time(seconds, 1_000, CLAUDE_SCOPE) == 501_000


def test_a_turns_repeat_of_its_calls_is_declared_and_never_read():
    turn = {"codex.turn.token_usage.input_tokens": 53_840, "model": "gpt-6-luna"}
    mapping.declare(["codex.turn.token_usage.input_tokens", "span.type", "ttft_ms"])
    assert otel_usage(turn) == {}
    assert mapping.run_type(turn) == "chain"


def test_every_declared_name_is_one_a_rule_of_the_contract_reads():
    assert all(mapping.read_by_contract(name) for name in mapping.DECLARED)
    for name in (
        "gen_ai.system_instructions",
        "gen_ai.request.temperature",
        "gen_ai.prompt.0.content",
        "langsmith.metadata.thread_id",
        "openinference.span.kind",
        "codex.turn.token_usage.input_tokens",
        "user.email",
    ):
        assert mapping.read_by_contract(name), name


def test_names_no_rule_of_the_contract_reads_are_told_apart():
    """What real exporters send beside the mapped names; data-model 4.1 keeps it raw only."""
    for name in (
        "gen_ai.response.id",
        "gen_ai.response.finish_reasons",
        "gen_ai.agent.name",
        "gen_ai.tool.name",
        "gen_ai.tool.call.id",
        "model",
        "thread_id",
        "user.id",
        "organization.id",
        "codex.response.receive_wait_ms",
    ):
        assert not mapping.read_by_contract(name), name
