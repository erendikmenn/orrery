"""Lockfile interoperability regressions; no provider calls or credentials."""

from openai.types.chat import ChatCompletion
from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.openai import OpenAIProvider


def main() -> None:
    response = ChatCompletion.model_validate(
        {
            "id": "fixture",
            "object": "chat.completion",
            "created": 1,
            "model": "gpt-4o-mini",
            "choices": [],
            "usage": {
                "prompt_tokens": 84,
                "completion_tokens": 15,
                "total_tokens": 99,
                "prompt_tokens_details": {"cached_tokens": 0, "audio_tokens": 0},
                "completion_tokens_details": {
                    "reasoning_tokens": 0,
                    "audio_tokens": 0,
                    "accepted_prediction_tokens": 0,
                    "rejected_prediction_tokens": 0,
                },
            },
        }
    )
    model = OpenAIChatModel(
        "gpt-4o-mini",
        provider=OpenAIProvider(
            base_url="http://127.0.0.1:24600/v1", api_key="fake-local-test-only"
        ),
    )
    usage = model._map_usage(response)
    assert (usage.input_tokens, usage.output_tokens) == (84, 15)
    assert usage.opentelemetry_attributes()["gen_ai.usage.input_tokens"] == 84
    assert usage.opentelemetry_attributes()["gen_ai.usage.output_tokens"] == 15


if __name__ == "__main__":
    main()
