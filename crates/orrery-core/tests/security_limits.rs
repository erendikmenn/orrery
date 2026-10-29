//! Boundary oracles from campaign LIM, independent of implementation constants.
use orrery_core::experiment::{ExperimentStatus, StatusInputs, derive_status};
use orrery_core::feedback::{StatsAccumulator, StatsGroup, value_label};
use orrery_core::run::{Payload, truncate_chars, truncate_utf8};
use orrery_core::thread::{thread_id_from_metadata, thread_id_from_otel};
use orrery_core::time::Timestamp;
use serde_json::{Value, json};

#[test]
fn lim014_015_016_payload_thresholds_and_unicode_cuts() {
    assert!(!Payload::must_offload(65_536));
    assert!(Payload::must_offload(65_537));
    for prefix in [8_188, 8_189, 8_190, 8_191, 8_192] {
        let text = format!("{}😀tail", "x".repeat(prefix));
        let preview = truncate_utf8(&text, 8_192);
        let expected = if prefix == 8_188 { 8_192 } else { prefix };
        assert_eq!(preview.len(), expected);
        assert!(text.starts_with(preview));
    }
    for count in [2_048, 2_049] {
        let text = "😀".repeat(count);
        assert_eq!(truncate_chars(&text, 2_048).chars().count(), 2_048);
        assert_eq!(
            text.chars().count(),
            count,
            "truncation must not mutate the payload"
        );
    }
}

#[test]
fn lim017_thread_id_bytes_and_fallback_match_both_protocols() {
    for size in [1_024, 1_025] {
        let long = "a".repeat(size);
        let metadata = json!({"thread_id": long, "session_id": "fallback"});
        let expected = if size == 1_024 {
            long.as_str()
        } else {
            "fallback"
        };
        assert_eq!(
            thread_id_from_metadata(metadata.as_object().unwrap()).as_deref(),
            Some(expected)
        );
        assert_eq!(
            thread_id_from_otel(|name| match name {
                "session.id" => metadata.get("thread_id"),
                "gen_ai.conversation.id" => metadata.get("session_id"),
                _ => None,
            })
            .as_deref(),
            Some(expected)
        );
        assert_eq!(metadata["thread_id"].as_str().unwrap().len(), size);
    }
}

#[test]
fn lim035_feedback_caps_preserve_counts_and_deterministic_selection() {
    for key_count in [100, 101] {
        for label_count in [20, 21] {
            let mut stats = StatsAccumulator::new();
            for key in 0..key_count {
                for label in 0..label_count {
                    stats.add_group(&StatsGroup {
                        key: &format!("key{key:03}"),
                        value_label: Some(&format!("label{label:02}")),
                        count: 1,
                        scored: 0,
                        score_sum: 0.0,
                        errors: 0,
                        comments: 0,
                    });
                }
            }
            let result = stats.finish();
            assert_eq!(result.len(), 100);
            for value in result.values() {
                assert_eq!(value.values.len(), 20);
                assert_eq!(value.n, label_count);
            }
            assert!(result.contains_key("key000"));
            assert!(result.contains_key("key099"));
            assert!(!result.contains_key("key100"));
        }
    }
    for bytes in [256, 257] {
        let value = Value::String("a".repeat(bytes - 2));
        assert_eq!(value.to_string().len(), bytes);
        assert_eq!(value_label(&value).is_some(), bytes == 256);
        let mut stats = StatsAccumulator::new();
        stats.add_group(&StatsGroup {
            key: "k",
            value_label: value_label(&value).as_deref(),
            count: 1,
            scored: 0,
            score_sum: 0.0,
            errors: 0,
            comments: 0,
        });
        let result = stats.finish();
        assert_eq!(result["k"].n, 1);
        assert_eq!(result["k"].values.len(), usize::from(bytes == 256));
    }
}

#[test]
fn lim051_status_changes_at_exact_microsecond_boundaries() {
    let origin = Timestamp::from_micros(1_000_000);
    for (open_roots, seconds) in [(0, 300), (1, 3_600)] {
        let input = StatusInputs {
            end_time: None,
            sdk_ended_at: None,
            created_at: origin,
            open_roots,
            last_activity: Some(origin),
            last_root_end: Some(origin),
        };
        for delta in [-1, 0, 1] {
            let at = origin.saturating_add_micros(seconds * 1_000_000 + delta);
            let actual = derive_status(&input, at);
            assert_eq!(
                actual.status,
                if delta < 0 {
                    ExperimentStatus::Running
                } else {
                    ExperimentStatus::Finished
                }
            );
            assert_eq!(
                input.last_activity,
                Some(origin),
                "deriving state is read-only"
            );
        }
    }
}

#[test]
fn lim033_parent_rollup_512_and_513_edges() {
    use orrery_core::ids::RunId;
    use orrery_core::rollup::{UsageNode, rollups};
    use orrery_core::usage::TokenUsage;
    for edges in [512, 513] {
        let ids: Vec<_> = (0..edges + 2).map(|_| RunId::new_v7()).collect();
        let nodes: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| UsageNode {
                run_id: *id,
                parent_run_id: i.checked_sub(1).map(|index| ids[index]),
                dotted_order: None,
                run_type: Some(if i == edges + 1 { "llm" } else { "chain" }.to_owned()),
                tokens: TokenUsage {
                    total_tokens: (i == edges + 1).then_some(1),
                    ..TokenUsage::default()
                },
                cost: orrery_core::usage::CostUsage::default(),
            })
            .collect();
        let rolled = rollups(&nodes);
        assert_eq!(
            rolled[&ids[1]].tokens.total_tokens,
            (edges == 512).then_some(1)
        );
        assert_eq!(
            rolled[&ids[0]].tokens.total_tokens,
            Some(1),
            "root totals still include the whole trace"
        );
    }
}

#[test]
fn lim037_compiled_regex_128_kib_boundary() {
    use orrery_core::pricing::compile_pattern;
    let expression = |n| format!("(a|b){{{n}}}");
    // regex bytecode uses whole instructions, so an arbitrary exact byte is
    // not expressible. Independently bracket the adjacent repeat counts at
    // the documented 128 KiB program budget, then verify the product gate.
    let fits = |n| {
        regex::RegexBuilder::new(&expression(n))
            .size_limit(128 * 1024)
            .dfa_size_limit(128 * 1024)
            .build()
            .is_ok()
    };
    let (mut low, mut high) = (1, 100_000);
    assert!(fits(low));
    assert!(!fits(high));
    while high - low > 1 {
        let mid = i32::midpoint(low, high);
        if fits(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    assert!(compile_pattern(&expression(low)).is_ok());
    assert!(compile_pattern(&expression(high)).is_err());
}
