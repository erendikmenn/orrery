# 0001. Record architecture decisions

- **Status:** Accepted
- **Date:** 2026-10-27

## Context

orrery starts with a set of infrastructure decisions that came out of a long
research effort (the [research report](../research/infrastructure-research.tr.md),
in Turkish). Several of them deliberately differ from the report's long-term
recommendation, for example ClickHouse now instead of a custom Rust + S3 trace
engine. Some will be revisited: the storage engine, the code-evaluator sandbox,
the repository license.

Much of the code will be written by AI agents and by people who did not take
part in the research. They need to find out quickly what was decided, why, and
what was rejected, without reading the full report or the chat history in
which the decisions were made. [`docs/architecture.md`](../architecture.md)
describes the current design, but a design document is rewritten as the design
changes and loses the reasoning behind each choice.

## Decision

We record every significant architecture decision as an Architecture Decision
Record (ADR), in the lightweight format popularized by Michael Nygard, with an
explicit "Alternatives considered" section.

- ADRs live in `docs/adr/` as `NNNN-kebab-case-title.md`, numbered
  sequentially with four digits and never renumbered.
- Each ADR has a status (`Proposed`, `Accepted`, `Deprecated`, or
  `Superseded by NNNN`), a date, and the sections **Context**, **Decision**,
  **Consequences** and **Alternatives considered** (each alternative with the
  reason it was rejected).
- An accepted ADR is not rewritten. To change a decision, write a new ADR that
  supersedes it and update only the old ADR's status line and the index.
  Typos and broken links may be fixed in place.
- `docs/adr/README.md` is the index and holds the template.
- `docs/architecture.md` describes the current design and links to the ADRs
  that justify it. A change that alters an architectural decision updates the
  architecture document and adds or supersedes an ADR in the same pull
  request.
- ADRs are written in English, like all repository documentation.
- What counts as significant: anything that is expensive to reverse or that
  constrains several components. Examples: storage engines and schemas,
  protocols and wire formats, process and role boundaries, security and
  tenancy models, dependency and license policy, testing strategy.

## Consequences

- Decisions and their reasoning are versioned with the code and reviewed in
  the same pull requests.
- New contributors and agents can read a short index instead of the research
  report.
- Writing an ADR adds some overhead to structural changes; that is intended.
- Superseded ADRs stay in the repository, so the history of a decision remains
  visible.

## Alternatives considered

- **Only `docs/architecture.md`, no ADRs.** Rejected: the document describes
  the current state, and the reasons for past choices and rejected options get
  lost as it is edited.
- **A wiki or the issue tracker.** Rejected: not versioned with the code, not
  reviewed with it, and tied to a hosting service the private repository may
  move away from.
- **MADR or a full RFC process.** Rejected for now: heavier templates and
  review steps than a small team needs. The Nygard format plus an alternatives
  section captures what matters.
