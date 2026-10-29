"""Evaluator execution (docs/architecture.md section 10, ADR 0016).

- :mod:`.templates` renders a judge's ``{{ path }}`` prompt templates.
- :mod:`.judge` runs an LLM-as-judge through the LLM proxy and maps its
  answer to feedback.
- :mod:`.sandbox` runs a code evaluator in a separate ``python -I``
  process with limits.
- :mod:`.results` is what an evaluation produces: feedback results, and
  evaluator errors.
"""
