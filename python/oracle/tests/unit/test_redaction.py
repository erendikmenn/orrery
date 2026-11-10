from orrery_oracle.model.redaction import (
    DEFAULT_REDACTED,
    MAX_DROP_KEYS,
    MAX_KEY_BYTES,
    RESERVED,
    Policy,
    redact,
    valid_policy,
)


def test_the_shared_lists_are_disjoint_and_hold_the_identity_attributes() -> None:
    assert not (DEFAULT_REDACTED & RESERVED)
    assert {
        "user.email",
        "user.account_id",
        "user.account_uuid",
        "user.full_name",
        "user.name",
        "user.groups",
        "enduser.id",
    } == set(DEFAULT_REDACTED)
    assert {"gen_ai.request.model", "langsmith.project"} <= RESERVED


def test_a_policy_keeps_and_drops_keys_and_its_fallback_never_removes_less() -> None:
    policy = Policy(keep_keys=frozenset({"user.email"}), drop_keys=frozenset({"user.id"}))
    effective = policy.effective()
    assert "user.email" not in effective
    assert "user.id" in effective
    assert "user.name" in effective
    fallback = policy.fallback()
    assert fallback >= effective
    assert "user.email" in fallback


def test_policies_are_validated_like_the_contract_says() -> None:
    assert valid_policy(["user.email"], ["user.id"])
    assert not valid_policy(["user.id"], [])
    assert not valid_policy([], ["gen_ai.request.model"])
    assert not valid_policy([], [""])
    assert not valid_policy([], ["x" * (MAX_KEY_BYTES + 1)])
    assert not valid_policy([], [f"k{i}" for i in range(MAX_DROP_KEYS + 1)])
    assert valid_policy([], ["x" * MAX_KEY_BYTES])


def test_redaction_is_exact_on_the_whole_key_and_never_reads_values() -> None:
    attributes = {
        "user.email": "person@example.invalid",
        "USER.EMAIL": "kept",
        "user.email.extra": "kept",
        "note": "person@example.invalid",
    }
    kept, removed = redact(attributes, DEFAULT_REDACTED)
    assert removed == ["user.email"]
    assert "USER.EMAIL" in kept
    assert "user.email.extra" in kept
    assert kept["note"] == "person@example.invalid"
