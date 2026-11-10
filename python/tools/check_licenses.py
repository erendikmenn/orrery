"""Check the licenses of every third-party dependency against the policy.

Usage: python tools/check_licenses.py <repository root>

The policy is ADR 0009 (an allowlist of permissive licenses) plus the
exceptions recorded in ADR 0011, ADR 0020 and ADR 0032. Five package sets are checked:

- Rust: every package with a source in `cargo metadata --locked` (its SPDX
  `license` field; a crate with only a license file fails).
- Rust harness: the same check in the independent harness/ workspace, using
  its own Cargo.lock and reporting violations as rust-harness.
- Rust fuzz targets: likewise for the independent fuzz/ workspace, reported as
  rust-fuzz.
- Python: every distribution installed in the current environment, which
  `uv run --locked` syncs from python/uv.lock (PEP 639 `License-Expression`,
  else the license classifiers, else a short `License` field).
- UI: every package reported by `pnpm licenses list --json` in ui/.
- JS end-to-end tests: the same for js/e2e/ (the langsmith JS SDK under
  test and its dependencies).

SPDX expressions follow ADR 0009: `OR` needs one allowed option, `AND` needs
all parts allowed. Prints one line per violation and exits 1 if there is any.
"""

from __future__ import annotations

import datetime
import importlib.metadata
import json
import re
import subprocess
import sys
import tomllib
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from pathlib import Path

# ADR 0009: licenses allowed for anything orrery links, bundles or ships,
# including dev tooling. Compared case-insensitively.
ALLOWED = frozenset(
    {
        "MIT",
        "MIT-0",
        "Apache-2.0",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "ISC",
        "MPL-2.0",
        "Unicode-3.0",
        "Unicode-DFS-2016",
        "Zlib",
        "CC0-1.0",
    }
)
# SPDX exceptions allowed after WITH (ADR 0009: Apache-2.0 with the LLVM
# exception).
ALLOWED_EXCEPTIONS = frozenset({"LLVM-exception"})

# Per-package exceptions, (ecosystem, normalized name) -> license. ADR 0011:
# isbot and typing_extensions. ADR 0032: the UI's two fonts, under the SIL Open
# Font License, in ui/ only; no other package under the OFL passes.
PACKAGE_EXCEPTIONS = {
    ("ui", "isbot"): "Unlicense",
    ("python", "typing-extensions"): "PSF-2.0",
    ("ui", "@fontsource/inter"): "OFL-1.1",
    ("ui", "@fontsource/jetbrains-mono"): "OFL-1.1",
}

# ADR 0020: these are never global or shipped-code exceptions.
TEST_PACKAGE_EXCEPTIONS = {"numpy": "0BSD", "pillow": "MIT-CMU"}
TEST_LICENSE_EXCEPTIONS = frozenset({"PSF-2.0", "CNRI-Python"})
TEST_ONLY_GROUPS = frozenset({"test", "e2e"})

# Trove classifiers ("License :: OSI Approved :: <name>") and free-text
# License fields seen in the lockfiles, mapped to SPDX ids. A license that is
# neither SPDX nor listed here fails the check, so it gets looked at.
LICENSE_NAMES = {
    "mit license": "MIT",
    "mit": "MIT",
    "apache software license": "Apache-2.0",
    "apache license 2.0": "Apache-2.0",
    "apache license, version 2.0": "Apache-2.0",
    "bsd license": "BSD-3-Clause",
    "3-clause bsd license": "BSD-3-Clause",
    "bsd 3-clause license": "BSD-3-Clause",
    "bsd 2-clause license": "BSD-2-Clause",
    "isc license (iscl)": "ISC",
    "isc license": "ISC",
    "mozilla public license 2.0 (mpl 2.0)": "MPL-2.0",
    "python software foundation license": "PSF-2.0",
    "the unlicense (unlicense)": "Unlicense",
    "zlib/libpng license": "Zlib",
    "cc0 1.0 universal (cc0 1.0) public domain dedication": "CC0-1.0",
}

TOKEN = re.compile(r"\(|\)|[^\s()]+")


class LicenseError(ValueError):
    """An SPDX expression that cannot be parsed."""


def _tokens(expression: str) -> list[str]:
    # Old Cargo manifests write "MIT/Apache-2.0" for "MIT OR Apache-2.0".
    return TOKEN.findall(expression.replace("/", " OR "))


def allowed(expression: str, extra: Iterable[str] = ()) -> bool:
    """Whether an SPDX license expression is allowed by the policy.

    `extra` adds license ids allowed for this package only (an ADR 0011
    exception).
    """
    ids = {name.lower() for name in ALLOWED} | {name.lower() for name in extra}
    exceptions = {name.lower() for name in ALLOWED_EXCEPTIONS}
    tokens = _tokens(expression)
    if not tokens:
        raise LicenseError("empty license expression")
    position = 0

    def peek() -> str | None:
        return tokens[position] if position < len(tokens) else None

    def take() -> str:
        nonlocal position
        if position >= len(tokens):
            raise LicenseError(f"unexpected end of {expression!r}")
        token = tokens[position]
        position += 1
        return token

    def primary() -> bool:
        token = take()
        if token == "(":
            value = disjunction()
            if take() != ")":
                raise LicenseError(f"unbalanced parentheses in {expression!r}")
            return value
        if token in (")",) or token.upper() in ("AND", "OR", "WITH"):
            raise LicenseError(f"unexpected {token!r} in {expression!r}")
        license_id = token.removesuffix("+").lower()
        value = license_id in ids
        if (peek() or "").upper() == "WITH":
            take()
            exception = take().lower()
            value = value and exception in exceptions
        return value

    def conjunction() -> bool:
        value = primary()
        while (peek() or "").upper() == "AND":
            take()
            value = primary() and value
        return value

    def disjunction() -> bool:
        value = conjunction()
        while (peek() or "").upper() == "OR":
            take()
            value = conjunction() or value
        return value

    result = disjunction()
    if position != len(tokens):
        raise LicenseError(f"unexpected {tokens[position]!r} in {expression!r}")
    return result


def python_license(metadata: importlib.metadata.PackageMetadata) -> str | None:
    """The SPDX expression of an installed distribution, if it can be told."""
    expression = metadata.get("License-Expression")
    if expression:
        return expression.strip()
    names = [
        classifier.split("::")[-1].strip()
        for classifier in metadata.get_all("Classifier") or []
        if classifier.startswith("License ::")
    ]
    ids = [LICENSE_NAMES.get(name.lower()) for name in names if name != "OSI Approved"]
    if ids and all(ids):
        return " OR ".join(sorted({i for i in ids if i}))
    field = (metadata.get("License") or "").strip()
    if field and "\n" not in field and len(field) <= 60:
        return LICENSE_NAMES.get(field.lower(), field)
    return None


def normalize(name: str) -> str:
    """PEP 503 name normalization (also harmless for crate and npm names)."""
    return re.sub(r"[-_.]+", "-", name).lower()


@dataclass(frozen=True)
class Package:
    ecosystem: str
    name: str
    version: str
    license: str | None
    test_only: bool = False


def manual_licenses() -> dict[tuple[str, str], str]:
    """Reviewed metadata supplements; never a license-policy exception."""
    rows = json.loads(Path(__file__).with_name("manual_licenses.json").read_text())
    result = {}
    for row in rows:
        name, version = row["package"], row["version"]
        if name != normalize(name) or not version or (name, version) in result:
            raise ValueError("invalid or duplicate manual license identity")
        datetime.date.fromisoformat(row["verified_on"])
        if not row["source_url"].startswith("https://"):
            raise ValueError("manual license needs an HTTPS source")
        allowed(row["license"])  # Validate syntax, without granting permission.
        result[name, version] = row["license"]
    return result


def check(packages: Iterable[Package]) -> list[str]:
    """One message per package whose license is unknown or not allowed."""
    problems = []
    reviewed = manual_licenses()
    reviewed_names = {name for name, _ in reviewed}
    for package in packages:
        label = f"{package.ecosystem}: {package.name} {package.version}"
        name = normalize(package.name)
        extra = []
        exception = PACKAGE_EXCEPTIONS.get((package.ecosystem, name))
        if exception:
            extra.append(exception)
        if package.ecosystem == "python" and package.test_only:
            extra.extend(TEST_LICENSE_EXCEPTIONS)
            if name in TEST_PACKAGE_EXCEPTIONS:
                extra.append(TEST_PACKAGE_EXCEPTIONS[name])
        expression = package.license
        if package.ecosystem == "python" and name in reviewed_names:
            verified = reviewed.get((name, package.version))
            if verified is None:
                problems.append(f"{label}: version requires manual license re-verification")
                continue
            if expression is None:
                expression = verified
            else:
                try:
                    allowed(expression)
                except LicenseError:
                    expression = verified
        if expression is None:
            problems.append(f"{label}: no SPDX license information")
            continue
        try:
            ok = allowed(expression, extra)
        except LicenseError as error:
            problems.append(f"{label}: {error}")
            continue
        if not ok:
            problems.append(f"{label}: license {expression!r} is not allowed (ADR 0009)")
    return problems


RUST_PROJECTS = (("rust", "."), ("rust-harness", "harness"), ("rust-fuzz", "fuzz"))


def rust_packages(repo: Path, ecosystem: str = "rust") -> Iterator[Package]:
    output = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    for package in json.loads(output)["packages"]:
        if package["source"] is not None:
            yield Package(ecosystem, package["name"], package["version"], package["license"])


def test_only_packages(lockfile: Path) -> set[tuple[str, str]]:
    """Prove scope from uv's resolved graph, conservatively across all markers.

    All versions/extras of a name share reachability: ambiguous resolutions can
    deny an exception but cannot accidentally grant one. Missing graph edges or
    local manifests fail closed, rather than trusting an installed package name.
    """
    lock = tomllib.loads(lockfile.read_text())
    packages = lock["package"]
    graph: dict[str, set[str]] = {}
    test_roots: set[str] = set()
    other_roots: set[str] = set()

    def groups(entries: dict[str, list[dict[str, str]]]) -> None:
        for group, dependencies in entries.items():
            roots = test_roots if group in TEST_ONLY_GROUPS else other_roots
            roots.update(normalize(dep["name"]) for dep in dependencies)

    groups(lock.get("manifest", {}).get("dependency-groups", {}))
    for package in packages:
        name = normalize(package["name"])
        edges = graph.setdefault(name, set())
        edges.update(normalize(dep["name"]) for dep in package.get("dependencies", []))
        for dependencies in package.get("optional-dependencies", {}).values():
            edges.update(normalize(dep["name"]) for dep in dependencies)
        groups(package.get("dev-dependencies", {}))
        source = package.get("source", {})
        local = next(
            (source[key] for key in ("editable", "virtual", "directory") if key in source), None
        )
        if local is not None:
            other_roots.add(name)
            manifest = tomllib.loads((lockfile.parent / local / "pyproject.toml").read_text())
            for requirement in manifest.get("build-system", {}).get("requires", []):
                match = re.match(r"[A-Za-z0-9_.-]+", requirement)
                if match is None:
                    raise ValueError("invalid build-system requirement")
                # Build requirements can be absent from uv.lock. If present,
                # their entire graph must be excluded from the exception.
                other_roots.add(normalize(match[0]))
    # A virtual workspace root can declare build requirements too.
    root = tomllib.loads(lockfile.with_name("pyproject.toml").read_text())
    for requirement in root.get("build-system", {}).get("requires", []):
        match = re.match(r"[A-Za-z0-9_.-]+", requirement)
        if match is None:
            raise ValueError("invalid build-system requirement")
        other_roots.add(normalize(match[0]))

    def closure(roots: set[str]) -> set[str]:
        seen: set[str] = set()
        pending = list(roots)
        while pending:
            name = pending.pop()
            if name not in seen:
                seen.add(name)
                pending.extend(graph.get(name, set()))
        return seen

    # A malformed graph must not grant exceptions through missing dependencies.
    if any(dep not in graph for edges in graph.values() for dep in edges):
        raise ValueError("uv.lock contains an unresolved dependency")
    if not test_roots <= graph.keys():
        raise ValueError("uv.lock contains an unresolved test-group dependency")
    names = closure(test_roots) - closure(other_roots)
    return {(normalize(p["name"]), p["version"]) for p in packages if normalize(p["name"]) in names}


def python_packages(lockfile: Path) -> Iterator[Package]:
    test_only = test_only_packages(lockfile)
    for distribution in importlib.metadata.distributions():
        name = distribution.metadata["Name"]
        if normalize(name).startswith("orrery-"):
            continue
        yield Package(
            "python",
            name,
            distribution.version,
            python_license(distribution.metadata),
            (normalize(name), distribution.version) in test_only,
        )


class NotInstalledError(RuntimeError):
    """The dependencies to check are not installed."""


# The pnpm projects of the repository: (ecosystem label, directory).
PNPM_PROJECTS = (("ui", "ui"), ("js-e2e", "js/e2e"), ("js-lab", "js/lab"))
# Every Python project with a lock of its own, checked in its own locked venv:
# (directory, dependency group that holds its test dependencies).
ISOLATED_PROJECTS = (
    ("python/lab", "test"),
    ("python/lab/envs/crewai", "test"),
    ("python/lab/envs/pydantic-ai", "test"),
    ("python/oracle/live", "dev"),
    ("fuzz/openapi", "test"),
    ("python/mutation", "test"),
)


def pnpm_packages(repo: Path, ecosystem: str, directory: str) -> Iterator[Package]:
    """The packages of the pnpm project in ``directory``."""
    # pnpm reads licenses from node_modules; without it every package would
    # be reported as "Unknown".
    project = repo / directory
    if not (project / "node_modules").is_dir():
        raise NotInstalledError(
            f"{directory}/node_modules is missing: run `just install` "
            f"(pnpm --dir {directory} install --frozen-lockfile) first"
        )
    output = subprocess.run(
        ["pnpm", "--dir", str(project), "licenses", "list", "--json"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    for license_name, entries in json.loads(output).items():
        for entry in entries:
            for version in entry["versions"]:
                yield Package(
                    ecosystem,
                    entry["name"],
                    version,
                    None if license_name == "Unknown" else license_name,
                )


def ui_packages(repo: Path) -> Iterator[Package]:
    """The packages of the UI."""
    return pnpm_packages(repo, "ui", "ui")


def main(argv: list[str]) -> int:
    if len(argv) == 3 and argv[1] == "--python-lock":
        packages = list(python_packages(Path(argv[2])))
        problems = check(packages)
        for problem in problems:
            print(problem)
        print(f"lab licenses: {len(packages)} distributions, {len(problems)} violations")
        return int(bool(problems))
    if len(argv) != 2:
        print("usage: check_licenses.py <repository root>", file=sys.stderr)
        return 2
    repo = Path(argv[1]).resolve()
    try:
        packages = [
            package
            for ecosystem, directory in RUST_PROJECTS
            for package in rust_packages(repo / directory, ecosystem)
        ]
        packages.extend(python_packages(repo / "python/uv.lock"))
        for ecosystem, directory in PNPM_PROJECTS:
            packages.extend(pnpm_packages(repo, ecosystem, directory))
    except (NotInstalledError, OSError, ValueError, KeyError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    for directory, group in ISOLATED_PROJECTS:
        project = repo / directory
        if not project.is_dir():
            print(f"error: {directory} is missing", file=sys.stderr)
            return 2
        result = subprocess.run(
            [
                "uv",
                "run",
                "--project",
                str(project),
                "--group",
                group,
                "--locked",
                "python",
                str(Path(__file__).resolve()),
                "--python-lock",
                str(project / "uv.lock"),
            ],
            check=False,
        )
        if result.returncode:
            return result.returncode
    problems = check(packages)
    for problem in problems:
        print(problem)
    if problems:
        print(f"{len(problems)} license problem(s)", file=sys.stderr)
        return 1
    counts = {
        ecosystem: sum(1 for p in packages if p.ecosystem == ecosystem)
        for ecosystem in (
            *(label for label, _ in RUST_PROJECTS),
            "python",
            *(label for label, _ in PNPM_PROJECTS),
        )
    }
    summary = ", ".join(f"{count} {ecosystem}" for ecosystem, count in counts.items())
    print(f"licenses: {summary} packages, all allowed (ADR 0009, ADR 0011, ADR 0020, ADR 0032)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
