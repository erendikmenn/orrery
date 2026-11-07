fn main() {
    orrery_fuzz::no_core_dumps();
    afl::fuzz!(|data: &[u8]| orrery_fuzz::targets::feedback_config::run(data));
}
