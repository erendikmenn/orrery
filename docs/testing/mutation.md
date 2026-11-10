# Mutation testing

`just mutants` measures whether the tests notice a broken line. It changes
the code one mutant at a time and runs the tests: a mutant that no test fails
on is a gap. Thresholds come from section 8.2 of the robustness plan.

```sh
just mutants                 # list the groups and thresholds
just mutants count           # count the mutants of every Rust group (cheap)
just mutants egress          # run a group, exit 1 below its threshold
just mutants auth --shard 1/4    # extra flags go to cargo mutants; not a gate result
```

Install the pinned tools first; the run refuses other versions:

```sh
cargo install --locked cargo-mutants --version 27.1.0
cargo install --locked cargo-nextest --version 0.9.148
```

mutmut needs no install: `python/mutation` locks it in its own environment
(ADR 0020 says why it is not in `python/uv.lock`).

## Files

| File | Holds |
| --- | --- |
| [.cargo/mutants.toml](../../.cargo/mutants.toml) | cargo-mutants settings and the accepted survivors. It rejects unknown keys, so groups cannot live here. |
| [.cargo/mutant-groups.toml](../../.cargo/mutant-groups.toml) | Groups, thresholds, whether a group needs containers, pinned tool versions. |
| [python/tools/mutants.py](../../python/tools/mutants.py) | Runs and scores a group, and validates both files in `just lint`. |
| [scripts/mutants.sh](../../scripts/mutants.sh) | Brings up and removes a group's containers. |

A run writes `target/mutants/<group>/`: `summary.json` with the score of each
scope and the mutants not killed, `run.log`, and cargo-mutants' `mutants.out/`
with one log and diff per mutant.
A run with extra flags writes `target/mutants/<group>-partial/` instead and
reports that it is not a gate result.

## How the score works

`score = caught / (caught + missed + timeout)`, per scope. Unviable mutants,
which do not build, are outside the score. Only a failing test is a kill. A
timeout stays in the denominator because under load it can be the machine and
not the mutant, so it needs a look; `summary.json` lists it. For mutmut, a mutant
no test reaches counts as missed.

A file with its own threshold (`policy.rs`, `budget.rs`) is scored apart from
the rest of its group, so a strict file cannot be averaged away.

A mutant is tested by the tests of the package it is in, including that
package's `tests/` directory. Pass `--test-workspace=true` to try a survivor
against every package; that makes the result partial.

## Groups with containers

`needs_stack` groups run the ignored tests too, against a compose project
named by `COMPOSE_PROJECT_NAME` (`deploy/.env` or the environment, default
`orrery-mutants`). The script starts the project and removes it and its data
afterwards, unless it was already running, and refuses the dev project
`orrery`. Set the host ports in `deploy/.env` if the defaults are taken.

`just lint` fails when a package of a group has tests marked `needs containers`
and the group does not declare `needs_stack`.

## Disk and load

Each job copies the tree and builds it, so `--jobs` stops at 8. Copies go
under `target/mutants/tmp`, not `/tmp`, and are removed at the end. A run
refuses to start, and stops if already running, below 80 GiB free
(`ORRERY_MUTANTS_MIN_FREE_GIB` sets another floor). Runs have `nice -n 10`,
at most 4 compile tasks and 4 test threads per job, so eight jobs stay within
32 cores.

Every process of a run, whichever runner it is, has a hard address-space limit
(`RLIMIT_AS`, inherited by everything `mutants.py` starts), 8 GiB by default
(`ORRERY_MUTANTS_MEM_LIMIT_GIB` sets another). A mutant that allocates without
bound aborts at the limit, in its test binary, instead of exhausting the machine.
The compose stack is started before the tool and is outside the limit.

## Accepted survivors

Kill a survivor with a test when it can be killed. An equivalent mutant goes
in `exclude_re` in `.cargo/mutants.toml`, directly below a comment that starts
with `# equivalent:` and says why no test can tell it apart. `just lint`
rejects an entry with no such comment. Excluding a mutant takes it out of the
denominator, so read the reason as carefully as a code change.

## The Python worker

mutmut runs from a staging copy in `target/mutants/python-worker/stage`, because
it runs tests one directory deeper than they sit and `test_evaluators.py` finds
`docs/contracts` by depth. It runs `python/worker/tests` only; the end-to-end
suite does not count towards the worker's score.
