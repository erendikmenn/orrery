fn main() {
    orrery_fuzz::no_core_dumps();
    afl::fuzz!(|data: &[u8]| orrery_fuzz::targets::evaluator_template::run(data));
}
