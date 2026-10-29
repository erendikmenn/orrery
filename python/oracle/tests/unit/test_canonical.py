from decimal import Decimal

import pytest

from orrery_oracle.model.canonical import CanonicalPolicy, canonical_bytes, clean_text, dumps, loads


def test_unicode_examples_and_targets():
    value = loads(b'{"t":"\\ud83d","pair":"\\ud83d\\ude00","nul":"x\\u0000y","bad":"\xff"}')
    assert value == {"t": "\ufffd", "pair": "😀", "nul": "x\0y", "bad": "\ufffd"}
    assert canonical_bytes(value) == '{"bad":"�","nul":"x\\u0000y","pair":"😀","t":"�"}'.encode()
    assert clean_text("\ud83d\ude00\ud83d") == "😀�"
    assert loads(dumps(value, nul="replace"))["nul"] == "x�y"
    with pytest.raises(ValueError, match="NUL"):
        clean_text("x\0y", nul="reject")


@pytest.mark.parametrize("atom", ['"İıŞğ汉字😀"', '"\\u0000"', "42", "null", "true", "false"])
def test_depth_limit_without_python_recursion(atom):
    source = "[" * 1000 + atom + "]" * 1000
    decoded = loads(source)
    assert dumps(decoded) == source
    with pytest.raises(ValueError, match="json_too_deep"):
        loads("[" + source + "]")
    with pytest.raises(ValueError, match="json_too_deep"):
        dumps([decoded])


def test_deep_objects_and_mixed_containers():
    text = '{"a":' * 1000 + "0" + "}" * 1000
    assert dumps(loads(text)) == text
    value = {"z": [True, None, {}, [], {"a": 2}], "b": 1}
    assert loads(dumps(value)) == value


@pytest.mark.parametrize(
    "source",
    [
        "",
        "[] []",
        "[1,]",
        '{"x":}',
        '{"x":1,}',
        "[01]",
        "[NaN]",
        "[Infinity]",
        "{1:2}",
        "[true false]",
        '"unterminated',
        "[",
        "1e",
    ],
)
def test_malformed_json_is_rejected(source):
    with pytest.raises(ValueError, match=r"JSON|Unterminated"):
        loads(source)


def test_g1_choices_are_explicit_and_exact():
    assert dumps(loads('{"b":1.0,"a":18446744073709551617}')) == (
        '{"a":18446744073709551617,"b":1.0}'
    )
    assert dumps(loads('{"b":1,"a":2}'), CanonicalPolicy(sort_keys=False)) == '{"b":1,"a":2}'
    assert dumps(Decimal("-0.0")) == "-0.0"
    assert dumps(Decimal("-0.0"), CanonicalPolicy(numbers="normalize")) == "0"
    assert loads("1e400") == Decimal("1e400")
    assert (
        dumps(Decimal("123456789012345678901234567890.10")) == "123456789012345678901234567890.10"
    )
    assert loads('{"a":1,"a":2}') == {"a": 2}
    with pytest.raises(ValueError, match="duplicate"):
        loads('{"a":1,"a":2}', CanonicalPolicy(duplicate_keys="reject"))
    with pytest.raises(ValueError, match="non-finite"):
        dumps(float("inf"))
