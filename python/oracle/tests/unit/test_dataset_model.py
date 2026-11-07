import pytest

from orrery_oracle.model.datasets import DatasetModel, attachments, splits


def test_history_reopen_and_strict_millisecond_versions():
    model = DatasetModel()
    model.write("create", "a", {"inputs": {"x": 1}, "created_at": "first"}, 1000)
    with pytest.raises(FileExistsError):
        model.write("create", "a", {}, 2000)
    model.write("update", "a", {"inputs": {"x": 2}}, 2000)
    model.tags["old"] = 1
    model.write("delete", "a", {}, 3000)
    assert model.read() == {}
    model.write("create", "a", {"inputs": {"x": 3}, "created_at": "later"}, 4000)
    assert model.read()["a"]["created_at"] == "first"
    assert model.read("old")["a"]["inputs"] == {"x": 1}
    assert model.version_at(2999) == 2
    with pytest.raises(ValueError, match=r"version|split|attachment"):
        model.write("update", "a", {}, 4999)
    assert len(model.snapshots) == 5


@pytest.mark.parametrize(
    "value",
    [[], ["x" * 257], ["a\0b"], ["a\u0085b"], [f"s{i}" for i in range(65)]],
)
def test_split_refusals(value):
    with pytest.raises(ValueError, match=r"version|split|attachment"):
        splits(value)


def test_base_is_an_ordinary_name_and_duplicates_do_not_count():
    assert splits(["base"]) == ["base"]
    assert splits(["train", "base"]) == ["train", "base"]
    assert splits(["x"] * 65) == ["x"]
    names = [f"s{i}" for i in range(64)]
    assert splits(names) == names
    assert splits([*names, "s0"]) == names


def test_split_order_and_utf8_limit():
    assert splits(["test", "train", "test"]) == ["test", "train"]
    assert splits("😀" * 64) == ["😀" * 64]
    with pytest.raises(ValueError, match=r"version|split|attachment"):
        splits("😀" * 65)


def test_attachment_operations_and_upload_precedence():
    original = {"a": b"a", "b": b"b"}
    assert attachments(original, {"b": b"new"}) == {"a": b"a", "b": b"new"}
    assert attachments(original, {"x": b"new"}, {"rename": {"a": "x"}}) == {"x": b"new"}
    with pytest.raises(ValueError, match=r"version|split|attachment"):
        attachments(original, {}, {"retain": ["a"], "rename": {"b": "a"}})
    with pytest.raises(ValueError, match=r"version|split|attachment"):
        attachments(original, {}, {"retain": ["missing"]})
    assert original == {"a": b"a", "b": b"b"}
