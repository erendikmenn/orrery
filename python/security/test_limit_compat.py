"""Compatibility-only LIM request boundaries."""

import json

from security.stack import Stack


def test_lim052_feedback_body_limit_and_encoding(stack: Stack) -> None:
    ids = stack.tenants[0].ids
    body = json.dumps({"run_id": ids["run_id"], "key": "lim052", "score": 1}).encode()
    wire = body + b" " * (1048576 - len(body))
    response = stack.request(
        stack.tenants[0],
        "POST",
        "/langsmith/feedback",
        content=wire,
        headers={"content-type": "application/json"},
    )
    assert response.status_code == 200
    for content, encoding, status in ((wire + b" ", "identity", 413), (body, "gzip", 422)):
        before = stack.snapshot()
        response = stack.request(
            stack.tenants[0],
            "POST",
            "/langsmith/feedback",
            content=content,
            headers={"content-type": "application/json", "content-encoding": encoding},
        )
        assert response.status_code == status
        assert before == stack.snapshot()
