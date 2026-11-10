"""Run and score the mutation groups of .cargo/mutant-groups.toml.

`just mutants` (scripts/mutants.sh) calls this tool; the script owns the
containers of a group with `needs_stack`, this tool owns everything else:

    mutants.py groups                 print the groups and their thresholds
    mutants.py validate               the `just lint` check of both config files
    mutants.py needs-stack <group>    exit 0 if the group needs containers, else 1
    mutants.py count                  count the mutants of every Rust group
    mutants.py run <group> [args]     run a group; args go to cargo mutants

A run writes target/mutants/<group>/: the tool's own output, run.log and
summary.json. It exits 0 when every scope of the group met its threshold, 1 when
one did not, 3 when the run did not finish.

Every process of a run has a hard limit on its address space (RLIMIT_AS, default
8 GiB, ORRERY_MUTANTS_MEM_LIMIT_GIB overrides it): a mutant that allocates without
bound dies by itself instead of taking the machine with it. The tool sets the
limit on itself, so everything it starts inherits it; the containers of a group
are started before it, by scripts/mutants.sh, and stay outside it.

The score of a scope is caught / (caught + missed + timeout), in percent. Only
a failing test counts as a kill. A timeout stays in the denominator but not in
the numerator: on a shared machine it can be load, and a real hang that a
threshold of 100 % cannot tolerate is decided by a person, not by the score.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import math
import os
import re
import resource
import shutil
import signal
import subprocess
import sys
import time
import tomllib
from collections import defaultdict
from collections.abc import Callable, Iterable, Mapping
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
GROUPS_FILE = ".cargo/mutant-groups.toml"
CONFIG_FILE = ".cargo/mutants.toml"
OUTPUT_DIR = ROOT / "target" / "mutants"
MUTATION_PROJECT = ROOT / "python" / "mutation"
WORKER = ROOT / "python" / "worker"

# Each job holds a full copy of the tree and its build output (robustness plan
# 8.1), so the free-disk floor below, not this limit, is what protects the disk.
MAX_JOBS = 8
# The floor of scripts/lib/campaign_guard.py; ORRERY_MUTANTS_MIN_FREE_GIB overrides it.
DEFAULT_MIN_FREE_GIB = 80
# RLIMIT_AS of every process of a run. A mutant that allocates without bound dies
# at this size; the rustc, linker and test peaks of a normal run stay below it.
DEFAULT_MEM_LIMIT_GIB = 8.0
MEM_LIMIT_VARIABLE = "ORRERY_MUTANTS_MEM_LIMIT_GIB"
DISK_POLL_SECONDS = 30.0
STOP_GRACE_SECONDS = 60.0
# Compile and test slots per job, so eight jobs together stay within the 32 cores.
BUILD_TASKS = "4"
TEST_THREADS = "4"

CARGO_TOOL = "cargo-mutants"
MUTMUT_TOOL = "mutmut"
# cargo-mutants exit codes for a run that reached the end of its mutants.
CARGO_FINISHED = (0, 2, 3)
EXIT_PASSED, EXIT_BELOW_THRESHOLD, EXIT_UNFINISHED = 0, 1, 3

CONTAINER_TEST = re.compile(r'#\[ignore = "needs containers: just test-integration"\]')
RUST_PACKAGE = re.compile(r"crates/([^/]+)/")


class ConfigError(ValueError):
    """A group definition that cannot be used."""


class RunError(RuntimeError):
    """Run output that cannot be scored."""


@dataclass(frozen=True)
class Scope:
    """Files scored together against one threshold."""

    name: str
    files: tuple[str, ...]
    threshold: float | None


@dataclass(frozen=True)
class Group:
    id: str
    name: str
    tool: str
    needs_stack: bool
    line_coverage: float | None
    branch_coverage: float | None
    files: tuple[str, ...]
    scopes: tuple[Scope, ...]

    @property
    def threshold_label(self) -> str:
        labels = [
            f"{scope.name} >= {scope.threshold:g} %"
            for scope in self.scopes
            if scope.threshold is not None
        ]
        return "; ".join(labels) or "reported"

    def scope_of(self, path: str) -> Scope:
        """The scope scoring a file: the first listing it, else the group's rest."""
        for scope in self.scopes[:-1]:
            if path in scope.files:
                return scope
        return self.scopes[-1]


@dataclass(frozen=True)
class Tally:
    """Mutant outcomes of one scope."""

    caught: int = 0
    missed: int = 0
    timeout: int = 0
    unviable: int = 0

    @property
    def viable(self) -> int:
        return self.caught + self.missed + self.timeout

    @property
    def score(self) -> float | None:
        return 100.0 * self.caught / self.viable if self.viable else None


def load_groups(root: Path = ROOT) -> dict[str, Group]:
    data = tomllib.loads((root / GROUPS_FILE).read_text())
    groups: dict[str, Group] = {}
    for entry in data["group"]:
        group = parse_group(entry)
        if group.id in groups:
            raise ConfigError(f"duplicate group id {group.id}")
        groups[group.id] = group
    return groups


def parse_group(entry: Mapping[str, Any]) -> Group:
    files = tuple(entry["files"])
    scopes = [
        Scope(
            ",".join(Path(path).name for path in scope["files"]),
            tuple(scope["files"]),
            scope["mutation_score"],
        )
        for scope in entry.get("scope", [])
    ]
    special = {path for scope in scopes for path in scope.files}
    rest = tuple(path for path in files if path not in special)
    scopes.append(Scope("others" if scopes else "all", rest, entry.get("mutation_score")))
    return Group(
        id=entry["id"],
        name=entry["name"],
        tool=entry.get("tool", CARGO_TOOL),
        needs_stack=entry["needs_stack"],
        line_coverage=entry.get("line_coverage"),
        branch_coverage=entry.get("branch_coverage"),
        files=files,
        scopes=tuple(scopes),
    )


def package_needs_containers(root: Path, package: str) -> bool:
    crate = root / "crates" / package
    return any(
        CONTAINER_TEST.search(source.read_text())
        for directory in ("src", "tests")
        for source in (crate / directory).rglob("*.rs")
    )


def unjustified_exclusions(config_text: str) -> list[str]:
    """The `exclude_re` entries with no `# equivalent:` comment directly above them."""
    entries = re.search(r"^exclude_re = \[\n(.*?)^\]", config_text, re.MULTILINE | re.DOTALL)
    if entries is None:
        return []
    problems = []
    previous = ""
    for line in entries.group(1).splitlines():
        text = line.strip()
        if text and not text.startswith("#") and not previous.startswith("# equivalent:"):
            problems.append(f"{CONFIG_FILE}: exclude_re entry {text} has no # equivalent: reason")
        if text.startswith("#"):
            previous = text
        elif text:
            previous = ""
    return problems


def validate(root: Path = ROOT) -> list[str]:
    """Every problem of the two config files, so a rename cannot shrink a group."""
    try:
        groups = load_groups(root)
    except (ConfigError, KeyError, TypeError, tomllib.TOMLDecodeError) as error:
        return [f"{GROUPS_FILE}: {error!r}"]
    problems = []
    for group in groups.values():
        if group.tool not in (CARGO_TOOL, MUTMUT_TOOL):
            problems.append(f"{group.id}: unknown tool {group.tool}")
        for scope in group.scopes:
            if scope.threshold is not None and not 0 < scope.threshold <= 100:
                problems.append(f"{group.id}: threshold {scope.threshold} out of range")
        for scope in group.scopes[:-1]:
            problems.extend(
                f"{group.id}: scope file {path} is not in the group"
                for path in scope.files
                if path not in group.files
            )
        problems.extend(
            f"{group.id}: {pattern} matches no file"
            for pattern in group.files
            if not any((root / path).is_file() for path in root.glob(pattern))
        )
        packages = {match.group(1) for path in group.files if (match := RUST_PACKAGE.match(path))}
        if "*" in packages:
            packages = {path.name for path in (root / "crates").iterdir()}
        needing = sorted(p for p in packages if package_needs_containers(root, p))
        if needing and not group.needs_stack:
            problems.append(f"{group.id}: needs_stack is false but {needing} have container tests")
    config = (root / CONFIG_FILE).read_text()
    try:
        tomllib.loads(config)
    except tomllib.TOMLDecodeError as error:
        problems.append(f"{CONFIG_FILE}: {error}")
    problems.extend(unjustified_exclusions(config))
    return problems


def tally_cargo(group: Group, outcomes: Mapping[str, Any]) -> tuple[dict[str, Tally], list[str]]:
    """The tally of each scope and the missed mutants, from an outcomes.json."""
    counts: dict[str, dict[str, int]] = {scope.name: defaultdict(int) for scope in group.scopes}
    fields = {
        "CaughtMutant": "caught",
        "MissedMutant": "missed",
        "Timeout": "timeout",
        "Unviable": "unviable",
    }
    missed = []
    mutants = [entry for entry in outcomes["outcomes"] if entry["scenario"] != "Baseline"]
    if len(mutants) != outcomes["total_mutants"]:
        raise RunError(f"{len(mutants)} outcomes of {outcomes['total_mutants']} mutants")
    for entry in mutants:
        mutant = entry["scenario"]["Mutant"]
        field = fields.get(entry["summary"])
        if field is None:
            raise RunError(f"unexpected outcome {entry['summary']} of {mutant['name']}")
        counts[group.scope_of(mutant["file"]).name][field] += 1
        if field in ("missed", "timeout"):
            missed.append(f"{field}: {mutant['name']}")
    return {name: Tally(**fields_) for name, fields_ in counts.items()}, sorted(missed)


def tally_mutmut(stats: Mapping[str, int]) -> Tally:
    """A mutant no test reaches, or a suspicious result, is not a kill."""
    if stats["check_was_interrupted_by_user"]:
        raise RunError("the mutmut run was interrupted")
    return Tally(
        caught=stats["killed"] + stats["segfault"],
        missed=stats["survived"] + stats["no_tests"] + stats["suspicious"],
        timeout=stats["timeout"],
        unviable=stats["skipped"],
    )


def verdicts(group: Group, tallies: Mapping[str, Tally]) -> tuple[list[dict[str, Any]], bool]:
    """Per scope results and whether the group passed; a scope with no mutant fails."""
    results = []
    passed = True
    for scope in group.scopes:
        tally = tallies.get(scope.name, Tally())
        score = tally.score
        met = scope.threshold is None or (score is not None and score >= scope.threshold)
        passed = passed and met
        results.append(
            {
                "scope": scope.name,
                "threshold": scope.threshold,
                **asdict(tally),
                "viable": tally.viable,
                "score": score,
                "met": met,
            }
        )
    return results, passed


def free_gib(path: Path) -> float:
    return shutil.disk_usage(path).free / 1024**3


def min_free_gib() -> float:
    return float(os.environ.get("ORRERY_MUTANTS_MIN_FREE_GIB", DEFAULT_MIN_FREE_GIB))


def memory_limit_bytes(environ: Mapping[str, str]) -> int:
    """The address space allowed to one process of a run."""
    text = environ.get(MEM_LIMIT_VARIABLE, str(DEFAULT_MEM_LIMIT_GIB))
    try:
        gib = float(text)
    except ValueError:
        raise ConfigError(f"{MEM_LIMIT_VARIABLE} is not a number of GiB: {text!r}") from None
    if not (math.isfinite(gib) and gib > 0):
        raise ConfigError(f"{MEM_LIMIT_VARIABLE} must be a positive number of GiB: {text!r}")
    return int(gib * 1024**3)


def limit_memory(limit: int) -> None:
    """Hard-limit the address space of this process and of everything it starts.

    A limit is inherited across fork and exec, so this one call covers cargo-mutants,
    cargo, nextest, rustc, the linker, the test binaries, uv and mutmut. A stricter
    limit already in place is kept.
    """
    _, hard = resource.getrlimit(resource.RLIMIT_AS)
    if hard != resource.RLIM_INFINITY:
        limit = min(limit, hard)
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))


def stop_session(process: subprocess.Popen[bytes], grace: float) -> None:
    """Stop the tool and everything it started, by the session it leads."""
    with contextlib.suppress(ProcessLookupError):
        os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(grace)
    except subprocess.TimeoutExpired:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()


def supervise(
    command: list[str],
    *,
    cwd: Path,
    env: Mapping[str, str],
    log: Path,
    floor_gib: float,
    free: Callable[[], float],
    poll: float = DISK_POLL_SECONDS,
    grace: float = STOP_GRACE_SECONDS,
) -> int | None:
    """Run a command to its end; None if free disk space fell below the floor."""
    with log.open("ab") as output:
        process = subprocess.Popen(
            command,
            cwd=cwd,
            env=dict(env),
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )

    def stop(signum: int, _frame: object) -> None:
        stop_session(process, grace)
        sys.exit(128 + signum)

    previous = {sig: signal.signal(sig, stop) for sig in (signal.SIGINT, signal.SIGTERM)}
    try:
        while True:
            try:
                return process.wait(poll)
            except subprocess.TimeoutExpired:
                if free() < floor_gib:
                    stop_session(process, grace)
                    return None
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)


def tool_version(command: list[str]) -> str:
    try:
        result = subprocess.run(command, capture_output=True, text=True, check=True)
    except (OSError, subprocess.CalledProcessError):
        return ""
    return result.stdout.strip()


def rust_tool_problems(root: Path = ROOT) -> list[str]:
    """Pinned tools that are missing or at another version, with their install line."""
    pins = tomllib.loads((root / GROUPS_FILE).read_text())["tools"]
    wanted = {
        "cargo-mutants": (pins["cargo_mutants"], ["cargo", "mutants", "--version"]),
        "cargo-nextest": (pins["cargo_nextest"], ["cargo", "nextest", "--version"]),
    }
    return [
        f"cargo install --locked {name} --version {version}"
        for name, (version, command) in wanted.items()
        if tool_version(command).split()[:2] != [name, version]
    ]


def cargo_file_args(files: Iterable[str]) -> list[str]:
    return [argument for path in files for argument in ("--file", path)]


def cargo_command(group: Group, jobs: int, output: Path, extra: list[str]) -> list[str]:
    command = ["cargo", "mutants", "--workspace", "--colors", "never"]
    command += ["--jobs", str(jobs), "--jobserver-tasks", BUILD_TASKS, "--output", str(output)]
    command += cargo_file_args(group.files)
    if group.needs_stack:
        command.append("--cargo-test-arg=--run-ignored=all")
    return command + extra


def mutant_environment(base: Mapping[str, str], scratch: Path) -> dict[str, str]:
    """The environment of the mutant jobs; the copies must land on the big disk."""
    env = dict(base)
    # Each copy builds into its own target/; a shared one would serialize the jobs.
    env.pop("CARGO_TARGET_DIR", None)
    env["TMPDIR"] = str(scratch)
    env["CARGO_TERM_COLOR"] = "never"
    # Debug info is most of the size of a build, and three copies have to fit.
    env["CARGO_PROFILE_DEV_DEBUG"] = "0"
    env["CARGO_PROFILE_TEST_DEBUG"] = "0"
    env.setdefault("NEXTEST_TEST_THREADS", TEST_THREADS)
    return env


def stage_worker(stage: Path) -> Path:
    """Copy the worker so that mutmut can add a level without breaking test paths.

    mutmut runs the tests from a `mutants/` copy, one directory deeper, and
    tests/test_evaluators.py finds docs/contracts by depth. In this layout
    worker/mutants/tests resolves `parents[3]` to the stage, which holds docs/.
    It also keeps mutmut's output out of the source tree.
    """
    shutil.rmtree(stage, ignore_errors=True)
    work = stage / "worker"
    skip = shutil.ignore_patterns("__pycache__", "*.pyc")
    for name in ("src", "tests"):
        shutil.copytree(WORKER / name, work / name, ignore=skip)
    shutil.copy2(WORKER / "pyproject.toml", work / "pyproject.toml")
    shutil.copytree(ROOT / "docs" / "contracts", stage / "docs" / "contracts")
    return work


def mutmut_command(*arguments: str) -> list[str]:
    project = ["uv", "run", "--project", str(MUTATION_PROJECT), "--group", "test", "--locked"]
    return [*project, "mutmut", *arguments]


def uv_environment(base: Mapping[str, str]) -> dict[str, str]:
    """Without the outer `uv run`'s environment, which is not the mutation project's."""
    return {key: value for key, value in base.items() if key != "VIRTUAL_ENV"}


def git_head() -> str:
    return tool_version(["git", "-C", str(ROOT), "rev-parse", "HEAD"])


def write_summary(output: Path, summary: dict[str, Any]) -> None:
    (output / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(f"{summary['group']}: {output / 'summary.json'}")
    for row in summary.get("scopes", []):
        score = "n/a" if row["score"] is None else f"{row['score']:.1f} %"
        print(
            f"  {row['scope']}: {score} (minimum {row['threshold']}), caught {row['caught']}, "
            f"missed {row['missed']}, timeout {row['timeout']}, unviable {row['unviable']}"
        )


def run_cargo_group(
    group: Group, jobs: int, extra: list[str], output: Path, floor_gib: float
) -> tuple[int | None, dict[str, Tally], list[str]]:
    scratch = OUTPUT_DIR / "tmp" / group.id
    shutil.rmtree(scratch, ignore_errors=True)
    scratch.mkdir(parents=True)
    try:
        code = supervise(
            cargo_command(group, jobs, output, extra),
            cwd=ROOT,
            env=mutant_environment(os.environ, scratch),
            log=output / "run.log",
            floor_gib=floor_gib,
            free=lambda: free_gib(output),
        )
    finally:
        # The copies of a stopped run stay behind otherwise.
        shutil.rmtree(scratch, ignore_errors=True)
    if code not in CARGO_FINISHED:
        return code, {}, []
    outcomes = json.loads((output / "mutants.out" / "outcomes.json").read_text())
    tallies, missed = tally_cargo(group, outcomes)
    return code, tallies, missed


def run_mutmut_group(
    group: Group, jobs: int, extra: list[str], output: Path, floor_gib: float
) -> tuple[int | None, dict[str, Tally], list[str]]:
    work = stage_worker(output / "stage")
    env = uv_environment(os.environ)
    code = supervise(
        mutmut_command("run", "--max-children", str(jobs), *extra),
        cwd=work,
        env=env,
        log=output / "run.log",
        floor_gib=floor_gib,
        free=lambda: free_gib(output),
    )
    if code != 0:
        return code, {}, []
    subprocess.run(mutmut_command("export-cicd-stats"), cwd=work, env=env, check=True)
    stats = json.loads((work / "mutants" / "mutmut-cicd-stats.json").read_text())
    results = subprocess.run(
        mutmut_command("results"), cwd=work, env=env, check=True, capture_output=True, text=True
    ).stdout
    (output / "results.txt").write_text(results)
    missed = sorted(line.strip() for line in results.splitlines() if line.strip())
    return code, {group.scopes[-1].name: tally_mutmut(stats)}, missed


def output_directory(group: Group, extra: list[str]) -> Path:
    """Extra arguments can narrow a run: it must not replace a group's full result."""
    return OUTPUT_DIR / (f"{group.id}-partial" if extra else group.id)


def run_group(group: Group, jobs: int, extra: list[str]) -> int:
    try:
        memory_limit = memory_limit_bytes(os.environ)
    except ConfigError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    limit_memory(memory_limit)
    floor_gib = min_free_gib()
    output = output_directory(group, extra)
    output.mkdir(parents=True, exist_ok=True)
    if free_gib(output) < floor_gib:
        print(f"error: less than {floor_gib:g} GiB free", file=sys.stderr)
        return EXIT_UNFINISHED
    (output / "run.log").unlink(missing_ok=True)
    started = time.time()
    runner = run_cargo_group if group.tool == CARGO_TOOL else run_mutmut_group
    reason = "see log"
    try:
        code, tallies, missed = runner(group, jobs, extra, output, floor_gib)
    except RunError as error:
        code, tallies, missed, reason = None, {}, [], str(error)
    else:
        if code is None:
            reason = "free disk space fell below the floor"
    summary: dict[str, Any] = {
        "group": group.id,
        "name": group.name,
        "tool": group.tool,
        "commit": git_head(),
        "jobs": jobs,
        "memory_limit_bytes": memory_limit,
        "needs_stack": group.needs_stack,
        "seconds": round(time.time() - started),
        "exit_code": code,
        "gate_result": not extra,
        "log": str(output / "run.log"),
    }
    if not tallies:
        summary.update(finished=False, reason=reason)
        write_summary(output, summary)
        return EXIT_UNFINISHED
    scopes, passed = verdicts(group, tallies)
    summary.update(finished=True, scopes=scopes, passed=passed, not_killed=missed)
    write_summary(output, summary)
    if extra:
        print("partial run: extra arguments were given, this is not a gate result")
    return EXIT_PASSED if passed else EXIT_BELOW_THRESHOLD


def count_cargo_group(group: Group, root: Path = ROOT) -> dict[str, int]:
    command = ["cargo", "mutants", "--list", "--json", "--workspace", *cargo_file_args(group.files)]
    result = subprocess.run(command, cwd=root, check=True, capture_output=True, text=True)
    counts = {scope.name: 0 for scope in group.scopes}
    for mutant in json.loads(result.stdout):
        counts[group.scope_of(mutant["file"]).name] += 1
    return counts


def count_groups(groups: Mapping[str, Group]) -> dict[str, Any]:
    rows: dict[str, Any] = {}
    for group in groups.values():
        row: dict[str, Any] = {
            "name": group.name,
            "threshold": group.threshold_label,
            "needs_stack": group.needs_stack,
        }
        if group.tool == CARGO_TOOL:
            scopes = count_cargo_group(group)
            row.update(generated=sum(scopes.values()), scopes=scopes)
        else:
            row["generated"] = None
            row["note"] = "mutmut lists its mutants only by running them"
        rows[group.id] = row
    return rows


def print_groups(groups: Mapping[str, Group]) -> None:
    for group in groups.values():
        stack = "stack" if group.needs_stack else "no stack"
        print(f"{group.id:<14} {stack:<9} {group.threshold_label}  ({group.name})")


def parse_arguments(argv: list[str]) -> tuple[argparse.Namespace, list[str]]:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0] if __doc__ else None)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("groups")
    commands.add_parser("validate")
    commands.add_parser("count")
    commands.add_parser("needs-stack").add_argument("group")
    run = commands.add_parser("run")
    run.add_argument("group")
    run.add_argument("--jobs", type=int, default=MAX_JOBS, choices=range(1, MAX_JOBS + 1))
    return parser.parse_known_args(argv)


def main(argv: list[str]) -> int:
    arguments, extra = parse_arguments(argv)
    if extra and arguments.command != "run":
        print(f"error: unexpected arguments {extra}", file=sys.stderr)
        return 2
    if arguments.command == "validate":
        problems = validate()
        for problem in problems:
            print(problem)
        print(f"mutants: {len(problems)} problem(s)")
        return int(bool(problems))
    groups = load_groups()
    if arguments.command == "groups":
        print_groups(groups)
        return 0
    if arguments.command in ("needs-stack", "run") and arguments.group not in groups:
        print(f"error: no group {arguments.group}; `just mutants` lists them", file=sys.stderr)
        return 2
    if arguments.command == "needs-stack":
        return 0 if groups[arguments.group].needs_stack else 1
    wants_rust = arguments.command == "count" or groups[arguments.group].tool == CARGO_TOOL
    missing = rust_tool_problems() if wants_rust else []
    if missing:
        print("error: pinned tools are missing, run:", *missing, sep="\n  ", file=sys.stderr)
        return 2
    if arguments.command == "count":
        rows = count_groups(groups)
        OUTPUT_DIR.mkdir(parents=True, exist_ok=True)
        (OUTPUT_DIR / "counts.json").write_text(json.dumps(rows, indent=2) + "\n")
        print(json.dumps(rows, indent=2))
        return 0
    return run_group(groups[arguments.group], arguments.jobs, extra)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
