"""ClickHouse leaves U+0085 unescaped, and a snapshot reads every row of every table."""

from security.stack import json_rows


def test_a_value_holding_a_next_line_stays_in_its_row() -> None:
    assert json_rows('{"state": "a\u0085b"}\n{"state": "c"}\n') == [
        {"state": "a\u0085b"},
        {"state": "c"},
    ]
