from copy import deepcopy

import pytest

from orrery_oracle.model.feedback import FeedbackModel, feedback_stats, fits


def test_filing_and_creation_time_survive_upsert_and_tombstone():
    model = FeedbackModel()
    first = {"id": "one", "key": "q", "run_id": "original", "project_id": "project"}
    model.create(first, created_at="first")
    model.delete("one")
    assert model.live() == []
    model.create(
        {**first, "run_id": "other", "project_id": "other", "score": True}, created_at="later"
    )
    assert model.live()[0]["run_id"] == "original"
    assert model.live()[0]["project_id"] == "project"
    assert model.live()[0]["created_at"] == "first"


def test_config_rejection_is_atomic_and_comments_do_not_revalidate():
    model = FeedbackModel()
    model.create({"id": "one", "key": "q", "score": 5}, created_at="first")
    model.configs["q"] = {"type": "continuous", "min": 0, "max": 1}
    model.update("one", {"comment": "retained score"})
    before = deepcopy(model.rows)
    with pytest.raises(ValueError, match="score/value"):
        model.update("one", {"value": "new"})
    assert model.rows == before
    model.update("one", {"score": None})
    assert model.rows["one"]["score"] is None


@pytest.mark.parametrize(
    ("score", "value", "valid"),
    [
        (True, "yes", True),
        (0, 1, True),
        (None, True, False),
        (0.5, "yes", False),
        (None, None, True),
    ],
)
def test_categories(score, value, valid):
    config = {
        "type": "categorical",
        "categories": [{"value": 0, "label": "no"}, {"value": 1, "label": "yes"}],
    }
    assert fits(config, score, value) is valid


def test_stats_caps_types_and_boundaries():
    rows = [
        {"key": "q", "value": "x" * 256, "score": True, "comment": "yes"},
        {"key": "q", "value": "x" * 257, "score": False, "extra": {"error": True}},
    ]
    assert feedback_stats(rows) == {
        "q": {"n": 2, "avg": 0.5, "values": {"x" * 256: 1}, "errors": 1, "comments": 1}
    }
    many = [{"key": f"{i:03}", "value": str(j)} for i in range(101) for j in range(21)]
    stats = feedback_stats(many)
    assert len(stats) == 100
    assert "100" not in stats
    assert len(stats["000"]["values"]) == 20
