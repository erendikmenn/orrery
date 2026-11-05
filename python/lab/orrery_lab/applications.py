"""Small real framework applications; every invocation runs in a fresh process."""

from __future__ import annotations

import json
import os
from typing import Any

from .common import environment

ORDERS = {42: ("shipped", 7), 43: ("pending", 11), 44: ("delivered", 13)}
ORDER_ID = 42 + int(os.environ.get("ORRERY_LAB_CASE", "0")) % len(ORDERS)
STATUS, TOTAL = ORDERS[ORDER_ID]
FACT = f"Order {ORDER_ID} is {STATUS}. Its total is {TOTAL} dollars."
QUESTION = f"Use lookup_order for order {ORDER_ID}, then copy its exact status label."


def langchain_app(client: Any, project: str, provider: Any) -> str:
    from langchain.agents import create_agent
    from langchain_core.tools import tool
    from langchain_openai import ChatOpenAI

    @tool
    def lookup_order(order_id: int) -> str:
        """Look up the status of an order by integer ID."""
        assert order_id == ORDER_ID
        return FACT

    _, gateway, model = environment()
    agent = create_agent(
        ChatOpenAI(
            model=model, base_url=gateway, api_key="lab-local-only", max_tokens=128, streaming=True
        ),
        [lookup_order],
    )
    from langchain_core.tracers.langchain import LangChainTracer

    last = None
    for event in agent.stream(
        {"messages": [("user", QUESTION)]},
        config={
            "callbacks": [LangChainTracer(client=client, project_name=project)],
            "recursion_limit": 8,
        },
        stream_mode="values",
    ):
        last = event
    assert last
    return str(last["messages"][-1].content)


def langgraph_app(client: Any, project: str, provider: Any) -> str:
    from typing import TypedDict

    from langchain_core.tracers.langchain import LangChainTracer
    from langchain_openai import ChatOpenAI
    from langgraph.checkpoint.memory import MemorySaver
    from langgraph.graph import END, START, StateGraph

    class State(TypedDict):
        question: str
        research: str
        answer: str

    _, gateway, model = environment()
    llm = ChatOpenAI(model=model, base_url=gateway, api_key="lab-local-only", max_tokens=128)

    def researcher(state: State) -> dict[str, str]:
        return {
            "research": str(
                llm.invoke(
                    "Copy only the status label verbatim, without paraphrasing, from: " + FACT
                ).content
            )
        }

    def writer(state: State) -> dict[str, str]:
        return {
            "answer": str(
                llm.invoke("Repeat this status label exactly: " + state["research"]).content
            )
        }

    graph = StateGraph(State)
    graph.add_node("researcher", researcher)
    graph.add_node("writer", writer)
    graph.add_edge(START, "researcher")
    graph.add_edge("researcher", "writer")
    graph.add_edge("writer", END)
    agent = graph.compile(checkpointer=MemorySaver())
    result = agent.invoke(
        {"question": QUESTION},
        config={
            "configurable": {"thread_id": project},
            "callbacks": [LangChainTracer(client=client, project_name=project)],
        },
    )
    return str(result["answer"])


def agents_app(client: Any, project: str, provider: Any) -> str:
    from agents import (
        Agent,
        ModelSettings,
        OpenAIChatCompletionsModel,
        Runner,
        function_tool,
        set_trace_processors,
    )
    from openai import AsyncOpenAI
    from openinference.instrumentation.openai_agents import OpenAIAgentsInstrumentor

    set_trace_processors([])
    OpenAIAgentsInstrumentor().instrument(tracer_provider=provider)
    _, gateway, model = environment()
    llm = OpenAIChatCompletionsModel(
        model, openai_client=AsyncOpenAI(base_url=gateway, api_key="lab-local-only")
    )

    @function_tool
    def lookup_order(order_id: int) -> str:
        """Get the status for the requested order."""
        assert order_id == ORDER_ID
        return FACT

    specialist = Agent(
        name="Orders",
        instructions="You handle orders. Call lookup_order, then state the order status.",
        model=llm,
        tools=[lookup_order],
        model_settings=ModelSettings(max_tokens=128),
    )
    triage = Agent(
        name="Triage",
        instructions="Transfer all order questions to Orders.",
        model=llm,
        handoffs=[specialist],
        model_settings=ModelSettings(max_tokens=128),
    )
    return str(Runner.run_sync(triage, QUESTION, max_turns=5).final_output)


def llamaindex_app(client: Any, project: str, provider: Any) -> str:
    from llama_index.core import Document, VectorStoreIndex
    from llama_index.core.embeddings import MockEmbedding
    from llama_index.llms.openai_like import OpenAILike
    from openinference.instrumentation.llama_index import LlamaIndexInstrumentor

    LlamaIndexInstrumentor().instrument(tracer_provider=provider)
    _, gateway, model = environment()
    index = VectorStoreIndex.from_documents(
        [Document(text=f"Order {key} is {value[0]}.") for key, value in ORDERS.items()],
        embed_model=MockEmbedding(embed_dim=8),
    )
    llm = OpenAILike(
        model=model, api_base=gateway, api_key="lab-local-only", is_chat_model=True, max_tokens=128
    )
    return str(
        index.as_query_engine(llm=llm, similarity_top_k=3).query(
            f"Copy the exact status label of order {ORDER_ID}."
        )
    )


def pydantic_app(client: Any, project: str, provider: Any) -> str:
    from pydantic import BaseModel
    from pydantic_ai import Agent
    from pydantic_ai.models.instrumented import InstrumentationSettings
    from pydantic_ai.models.openai import OpenAIChatModel
    from pydantic_ai.providers.openai import OpenAIProvider

    class Answer(BaseModel):
        status: str

    _, gateway, model = environment()
    agent = Agent(
        OpenAIChatModel(model, provider=OpenAIProvider(base_url=gateway, api_key="lab-local-only")),
        output_type=Answer,
        model_settings={"max_tokens": 128},
    )

    agent.instrument = InstrumentationSettings(tracer_provider=provider)

    @agent.tool_plain
    def lookup_order(order_id: int) -> str:
        """Look up order status for the requested order."""
        assert order_id == ORDER_ID
        return FACT

    return str(agent.run_sync(QUESTION, usage_limits=None).output.model_dump_json())


def smolagents_app(client: Any, project: str, provider: Any) -> str:
    from openinference.instrumentation.smolagents import SmolagentsInstrumentor
    from smolagents import OpenAIServerModel, ToolCallingAgent, tool

    SmolagentsInstrumentor().instrument(tracer_provider=provider)
    _, gateway, model = environment()

    @tool
    def lookup_order(order_id: int) -> str:
        """Look up a fixture order.

        Args:
            order_id: The integer order identifier.
        """
        assert order_id == ORDER_ID
        return FACT

    agent = ToolCallingAgent(
        tools=[lookup_order],
        model=OpenAIServerModel(
            model_id=model, api_base=gateway, api_key="lab-local-only", max_tokens=128
        ),
        max_steps=3,
        verbosity_level=0,
    )
    return str(agent.run(QUESTION))


def crewai_app(client: Any, project: str, provider: Any) -> str:
    from crewai import LLM, Agent, Crew, Process, Task
    from crewai.events.event_bus import crewai_event_bus
    from crewai.tools import tool
    from openinference.instrumentation.crewai import CrewAIInstrumentor

    CrewAIInstrumentor().instrument(
        tracer_provider=provider, use_event_listener=True, create_llm_spans=True
    )
    _, gateway, model = environment()
    llm = LLM(
        model=model,
        provider="openai",
        base_url=gateway,
        api_key="lab-local-only",
        max_tokens=128,
        temperature=0,
    )

    @tool("lookup_order")
    def lookup_order(order_id: int) -> str:
        """Look up the status of an order by integer ID."""
        assert order_id == ORDER_ID
        return FACT

    researcher = Agent(
        role="Researcher",
        goal="Find order facts with lookup_order",
        backstory="You read the order system.",
        tools=[lookup_order],
        llm=llm,
        max_iter=3,
        verbose=False,
    )
    writer = Agent(
        role="Writer",
        goal="Repeat the status label you are given",
        backstory="You copy labels exactly.",
        llm=llm,
        max_iter=2,
        verbose=False,
    )
    research = Task(description=QUESTION, expected_output="The status label.", agent=researcher)
    answer = Task(
        description="Repeat the exact status label from the research.",
        expected_output="The status label only.",
        agent=writer,
        context=[research],
    )
    crew = Crew(
        agents=[researcher, writer],
        tasks=[research, answer],
        process=Process.sequential,
        tracing=False,
        verbose=False,
    )
    answer_text = str(crew.kickoff())
    # The listener ends the crew span on an event-bus thread after kickoff returns.
    assert crewai_event_bus.flush(timeout=30), "CrewAI event handlers did not finish"
    return answer_text


def raw_app(client: Any, project: str, provider: Any) -> str:
    from openai import OpenAI

    _, gateway, model = environment()
    tracer = provider.get_tracer("lab-genai")
    with tracer.start_as_current_span(
        "raw-agent", attributes={"gen_ai.operation.name": "invoke_agent"}
    ):
        with tracer.start_as_current_span(
            "lookup",
            attributes={
                "gen_ai.operation.name": "execute_tool",
                "gen_ai.tool.name": "lookup_order",
                "input.value": str(ORDER_ID),
                "output.value": FACT,
            },
        ):
            pass
        with tracer.start_as_current_span(
            "chat",
            attributes={
                "gen_ai.operation.name": "chat",
                "gen_ai.request.model": model,
                "gen_ai.input.messages": json.dumps(
                    [{"role": "user", "parts": [{"type": "text", "content": FACT}]}]
                ),
            },
        ) as span:
            llm = OpenAI(base_url=gateway, api_key="lab-local-only")
            answer = ""
            for chunk in llm.chat.completions.create(
                model=model,
                messages=[{"role": "user", "content": "Copy the exact status label from: " + FACT}],
                max_tokens=128,
                stream=True,
                stream_options={"include_usage": True},
            ):
                if chunk.choices:
                    answer += chunk.choices[0].delta.content or ""
                if chunk.usage:
                    span.set_attribute("gen_ai.usage.input_tokens", chunk.usage.prompt_tokens)
                    span.set_attribute("gen_ai.usage.output_tokens", chunk.usage.completion_tokens)
            span.set_attribute(
                "gen_ai.output.messages",
                json.dumps([{"role": "assistant", "parts": [{"type": "text", "content": answer}]}]),
            )
        try:
            with tracer.start_as_current_span("expected-tool-error"):
                raise ValueError("scripted lab tool failure")
        except ValueError:
            pass
    return answer


APPS = {
    "langchain": langchain_app,
    "langgraph": langgraph_app,
    "openai-agents": agents_app,
    "llamaindex": llamaindex_app,
    "pydantic-ai": pydantic_app,
    "smolagents": smolagents_app,
    "crewai": crewai_app,
    "raw-otel": raw_app,
}
