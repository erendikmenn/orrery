import ast
import re
from pathlib import Path

PACKAGE = Path(__file__).parents[2]
CONTRACTS = PACKAGE.parents[1] / "docs" / "contracts"


def test_public_model_functions_cite_existing_contract_anchors():
    anchors = {}
    for path in CONTRACTS.glob("*.md"):
        anchors[path.name] = {
            re.sub(r"[^\w -]", "", line.lstrip("# ").lower()).replace(" ", "-")
            for line in path.read_text().splitlines()
            if line.startswith("#")
        }
    for path in (PACKAGE / "src" / "orrery_oracle" / "model").glob("*.py"):
        for node in ast.walk(ast.parse(path.read_text())):
            if not isinstance(node, ast.FunctionDef | ast.ClassDef) or node.name.startswith("_"):
                continue
            citations = re.findall(r"Spec: ([\w-]+\.md)#([\w-]+)", ast.get_docstring(node) or "")
            assert citations, (path.name, node.name, "missing spec citation")
            for document, anchor in citations:
                assert anchor in anchors[document], (path.name, node.name, document, anchor)
