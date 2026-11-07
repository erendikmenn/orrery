//! One module per target of section 9.2 of the robustness plan, with the
//! name `just fuzz` takes.

macro_rules! targets {
    ($($name:ident),+ $(,)?) => {
        $(pub mod $name;)+

        /// Every target: its name and its entry point.
        pub const ALL: &[(&str, fn(&[u8]))] = &[$((stringify!($name), $name::run)),+];
    };
}

targets!(
    langsmith_multipart,
    langsmith_batch,
    lenient_json,
    body_decode,
    prescan_bounds,
    otlp_proto,
    otlp_json,
    otlp_normalize,
    dotted_order,
    langsmith_filter,
    filter_sql,
    archive_segment,
    blob_pointer_and_payload,
    signed_url,
    prefixed_secrets,
    evaluator_template,
    evaluator_schema,
    feedback_config,
    cursors,
    usage_and_pricing,
    merge_permutations,
    datasets_multipart,
    timestamps,
);
