"""Guard the oracle boundary without reading any production source."""

import ast
import sys
from pathlib import Path

SOURCE = Path(__file__).parents[2] / "src" / "orrery_oracle"


def test_imports_only_use_stdlib_or_approved_dependencies():
    allowed = sys.stdlib_module_names | {"orrery_oracle", "blake3", "zstandard"}
    for path in SOURCE.rglob("*.py"):
        tree = ast.parse(path.read_text())
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                assert all(alias.name.split(".")[0] in allowed for alias in node.names), path
            elif isinstance(node, ast.ImportFrom) and node.level == 0:
                assert node.module.split(".")[0] in allowed, path
        # Do not let dynamic import/eval bypass the static import guard.
        for node in ast.walk(tree):
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
                assert node.func.id not in {"__import__", "eval", "exec"}, path
