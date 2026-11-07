"""Check every dependency a uv lock excludes against a reviewed table.

Usage: python tools/check_lab_exclusions.py <repository root>
       python tools/check_lab_exclusions.py --inspect <project> [--allow-version-drift]

uv's `exclude-dependencies` drops a name from a lock, so the only thing an
exclusion can get wrong is a requirement or an import naming what it removed.
`lab_exclusions.json` records those as reviewed facts (ADR 0020). Repository
mode compares `[manifest].excludes` of every uv.lock with the table, then
reruns this file in `--inspect` mode inside each project's locked environment.

Inspect mode fails on an excluded package that is installed, on any
`Requires-Dist` line naming it, under any marker or extra, that differs from
the reviewed lines, on a reviewed line that no longer exists, and on a scanned
distribution importing a removed module outside its reviewed sites, at module
scope, or no longer importing it at a reviewed site. `--allow-version-drift`
ignores only the requirer's version: the latest-release canary needs it.

Only the standard library is used, since this runs in environments that know
nothing of the repository's tooling. A distribution installed only on another
platform is not scanned.
"""

from __future__ import annotations

import argparse
import ast
import json
import re
import subprocess
import sys
import tomllib
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass
from datetime import date
from importlib.metadata import Distribution, distributions
from pathlib import Path
from typing import Any

TABLE = Path(__file__).with_name("lab_exclusions.json")
REQUIREMENT_NAME = re.compile(r"\s*([A-Za-z0-9][A-Za-z0-9._-]*)")
DOTTED_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*")


def normalize(name: str) -> str:
    """The PEP 503 form of a distribution name."""
    return re.sub(r"[-_.]+", "-", name).lower()


@dataclass(frozen=True, order=True)
class Requirer:
    distribution: str
    version: str
    requirement: str


@dataclass(frozen=True, order=True)
class Site:
    file: str
    function: str
    module: str


@dataclass(frozen=True)
class Row:
    project: str
    excluded: str
    requirers: tuple[Requirer, ...]
    removed_modules: frozenset[str]
    scan_distributions: tuple[str, ...]
    import_sites: tuple[Site, ...]

    @property
    def label(self) -> str:
        return f"{self.project} excludes {self.excluded}"


def record(value: Any, names: set[str], what: str) -> Mapping[str, Any]:
    if not isinstance(value, dict) or set(value) != names:
        raise ValueError(f"{what} needs exactly the fields {sorted(names)}")
    return value


def text(value: Any, what: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{what} must be a non-empty string")
    return value


def texts(value: Any, what: str) -> list[str]:
    if not isinstance(value, list) or not value:
        raise ValueError(f"{what} must be a non-empty list")
    return [text(item, what) for item in value]


def parse_row(raw: Any) -> Row:
    row = record(
        raw,
        {
            "project",
            "excluded",
            "requirers",
            "removed_modules",
            "scan_distributions",
            "import_sites",
            "verified_on",
        },
        "an exclusion row",
    )
    date.fromisoformat(text(row["verified_on"], "verified_on"))
    if not isinstance(row["requirers"], list) or not row["requirers"]:
        raise ValueError("an exclusion row needs its requirers")
    if not isinstance(row["import_sites"], list):
        raise ValueError("import_sites must be a list")
    requirers = []
    for item in row["requirers"]:
        fields = record(item, {"distribution", "version", "requirement"}, "a requirer")
        requirers.append(Requirer(*(text(fields[k], k) for k in Requirer.__match_args__)))
    sites = []
    for item in row["import_sites"]:
        fields = record(item, {"file", "function", "module"}, "an import site")
        sites.append(Site(*(text(fields[k], k) for k in Site.__match_args__)))
    return Row(
        text(row["project"], "project"),
        normalize(text(row["excluded"], "excluded")),
        tuple(requirers),
        frozenset(texts(row["removed_modules"], "removed_modules")),
        tuple(texts(row["scan_distributions"], "scan_distributions")),
        tuple(sites),
    )


def load_rows(path: Path) -> list[Row]:
    data = json.loads(path.read_text())
    if not isinstance(data, list) or not data:
        raise ValueError("the exclusion table must be a non-empty list")
    rows = [parse_row(item) for item in data]
    if len({(row.project, row.excluded) for row in rows}) != len(rows):
        raise ValueError("the exclusion table repeats a project and name")
    return rows


def lock_excludes(repo: Path) -> set[tuple[str, str]]:
    """(project, name) for every exclusion in a uv.lock git knows of or would add."""
    listing = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    excludes: set[tuple[str, str]] = set()
    for relative in sorted(set(listing.split("\0")) - {""}):
        path = Path(relative)
        if path.name != "uv.lock" or not (repo / path).exists():
            continue
        manifest = tomllib.loads((repo / path).read_text()).get("manifest", {})
        excludes.update(
            (path.parent.as_posix(), normalize(n)) for n in manifest.get("excludes", [])
        )
    return excludes


def table_problems(rows: Iterable[Row], excludes: set[tuple[str, str]]) -> list[str]:
    reviewed = {(row.project, row.excluded) for row in rows}
    return [
        *(
            f"{project}/uv.lock excludes {name} with no reviewed row in {TABLE.name}"
            for project, name in sorted(excludes - reviewed)
        ),
        *(
            f"{TABLE.name}: the row for {name} in {project} matches no exclusion in a uv.lock"
            for project, name in sorted(reviewed - excludes)
        ),
    ]


def installed(path: list[str] | None = None) -> dict[str, Distribution]:
    """The distributions of the running environment, or of ``path``, by normalized name."""
    found = {}
    for distribution in distributions() if path is None else distributions(path=path):
        found[normalize(text(distribution.metadata["Name"], "a distribution name"))] = distribution
    return found


def requirement_problems(
    row: Row, environment: Mapping[str, Distribution], allow_version_drift: bool
) -> list[str]:
    declared = set()
    problems = []
    for name, distribution in sorted(environment.items()):
        for line in distribution.requires or ():
            match = REQUIREMENT_NAME.match(line)
            if match is None:
                problems.append(f"{row.label}: {name} has an unreadable requirement {line!r}")
            elif normalize(match[1]) == row.excluded:
                declared.add(Requirer(name, distribution.version, line))

    def compared(requirer: Requirer) -> tuple[str, str, str]:
        version = "" if allow_version_drift else requirer.version
        return normalize(requirer.distribution), version, requirer.requirement

    reviewed = {compared(requirer) for requirer in row.requirers}
    present = {compared(requirer) for requirer in declared}
    problems.extend(
        f"{row.label}: {found.distribution} {found.version} declares {found.requirement!r}, "
        "which no review covers"
        for found in sorted(declared)
        if compared(found) not in reviewed
    )
    problems.extend(
        f"{row.label}: the reviewed line {requirer.distribution} {requirer.version} "
        f"{requirer.requirement!r} no longer exists"
        for requirer in sorted(row.requirers)
        if compared(requirer) not in present
    )
    return problems


class ImportScan(ast.NodeVisitor):
    """Each import of a removed module, with the function it would run in."""

    def __init__(self, modules: frozenset[str]) -> None:
        self.modules = modules
        self.names: list[str] = []
        self.depth = 0
        self.found: list[tuple[str, str, int]] = []

    def note(self, name: str, line: int) -> None:
        module = name.split(".")[0]
        if module in self.modules:
            function = ".".join(self.names) if self.depth else ""
            self.found.append((function, module, line))

    def visit_Import(self, node: ast.Import) -> None:
        for alias in node.names:
            self.note(alias.name, node.lineno)

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        if node.level == 0 and node.module:
            self.note(node.module, node.lineno)

    def visit_Constant(self, node: ast.Constant) -> None:
        # `import_module("name")` and its kin take the name as a string.
        if isinstance(node.value, str) and DOTTED_NAME.fullmatch(node.value):
            self.note(node.value, node.lineno)

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        self.names.append(node.name)
        self.generic_visit(node)
        self.names.pop()

    def function(self, node: Any, name: str) -> None:
        # Decorators, defaults and annotations run when the function is defined.
        body = node.body if isinstance(node.body, list) else [node.body]
        for child in ast.iter_child_nodes(node):
            if not any(child is statement for statement in body):
                self.visit(child)
        self.names.append(name)
        self.depth += 1
        for statement in body:
            self.visit(statement)
        self.depth -= 1
        self.names.pop()

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self.function(node, node.name)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self.function(node, node.name)

    def visit_Lambda(self, node: ast.Lambda) -> None:
        self.function(node, "<lambda>")


def import_problems(row: Row, environment: Mapping[str, Distribution]) -> list[str]:
    problems = []
    seen: set[Site] = set()
    for name in row.scan_distributions:
        distribution = environment.get(normalize(name))
        if distribution is None:
            problems.append(f"{row.label}: the scanned distribution {name} is not installed")
            continue
        if distribution.files is None:
            problems.append(f"{row.label}: {name} does not list its files")
            continue
        for file in distribution.files:
            if file.suffix != ".py":
                continue
            location = file.as_posix()
            scan = ImportScan(row.removed_modules)
            try:
                source = Path(str(distribution.locate_file(file))).read_bytes()
            except OSError:
                problems.append(f"{row.label}: cannot read {location} of {name}")
                continue
            try:
                scan.visit(ast.parse(source))
            except (SyntaxError, ValueError):
                # Project templates are Python only once rendered. Nothing can
                # import one as it stands, but it must not name a module either.
                for module in sorted(row.removed_modules):
                    if re.search(rf"\b{re.escape(module)}\b".encode(), source):
                        problems.append(f"{row.label}: unparsable {location} names {module}")
                continue
            for function, module, line in scan.found:
                site = Site(location, function, module)
                if not function:
                    problems.append(f"{row.label}: {location}:{line} imports {module} on load")
                elif site not in row.import_sites:
                    problems.append(
                        f"{row.label}: {location}:{line} imports {module} in {function}, "
                        "outside the reviewed sites"
                    )
                seen.add(site)
    problems.extend(
        f"{row.label}: the reviewed site {site.function} in {site.file} "
        f"no longer imports {site.module}"
        for site in sorted(row.import_sites)
        if site not in seen
    )
    return problems


def inspect(
    row: Row, environment: Mapping[str, Distribution], allow_version_drift: bool = False
) -> list[str]:
    problems = []
    if row.excluded in environment:
        problems.append(f"{row.label}: {row.excluded} is installed")
    problems.extend(requirement_problems(row, environment, allow_version_drift))
    problems.extend(import_problems(row, environment))
    return problems


def run_inspect(repo: Path, project: str) -> int:
    """Rerun this file in the project's locked environment."""
    return subprocess.run(
        [
            "uv",
            "run",
            "--project",
            str(repo / project),
            "--group",
            "test",
            "--locked",
            "python",
            str(Path(__file__).resolve()),
            "--inspect",
            project,
        ],
        check=False,
    ).returncode


def check_repo(
    repo: Path, rows: list[Row], inspector: Callable[[Path, str], int] = run_inspect
) -> int:
    excludes = lock_excludes(repo)
    problems = table_problems(rows, excludes)
    for problem in problems:
        print(problem)
    failed = bool(problems)
    for project in sorted({project for project, _ in excludes} & {r.project for r in rows}):
        failed = bool(inspector(repo, project)) or failed
    print(f"lab exclusions: {len(excludes)} excluded, {len(rows)} reviewed, failed={failed}")
    return int(failed)


def check_environment(
    project: str,
    rows: list[Row],
    environment: Mapping[str, Distribution],
    allow_version_drift: bool,
) -> int:
    selected = [row for row in rows if row.project == project]
    if not selected:
        raise ValueError(f"no reviewed row names {project}")
    problems = [
        problem for row in selected for problem in inspect(row, environment, allow_version_drift)
    ]
    for problem in problems:
        print(problem)
    print(f"{project}: {len(environment)} distributions, {len(problems)} exclusion violations")
    return int(bool(problems))


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Check uv lock exclusions against their review.")
    parser.add_argument("repository", nargs="?", type=Path)
    parser.add_argument("--inspect", metavar="PROJECT")
    parser.add_argument("--allow-version-drift", action="store_true")
    args = parser.parse_args(argv[1:])
    if (args.repository is None) == (args.inspect is None) or (
        args.allow_version_drift and args.inspect is None
    ):
        parser.error("give a repository root, or --inspect with a project")
    try:
        rows = load_rows(TABLE)
        if args.inspect is not None:
            return check_environment(args.inspect, rows, installed(), args.allow_version_drift)
        return check_repo(args.repository.resolve(), rows)
    except (OSError, ValueError, tomllib.TOMLDecodeError, subprocess.SubprocessError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
