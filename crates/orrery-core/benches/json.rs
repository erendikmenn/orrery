//! The token-preserving JSON parser: parse and serialize throughput by
//! shape of the text, since each shape pays for something else (strings for
//! scanning, escapes for decoding, numbers for validation and one allocation
//! each, objects for keys). See `docs/benchmarks.md`.
//!
//! ```sh
//! cargo bench -p orrery-core --bench json
//! ```

// Benchmark code: failures panic.
#![allow(clippy::unwrap_used, clippy::cast_precision_loss)]

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::{Duration, Instant};

const SIZE: usize = 4 << 20;

/// `item(n)`, comma-separated, inside `[]`, until the text is `SIZE` long.
fn array(item: impl Fn(usize) -> String) -> String {
    let mut text = String::from("[");
    let mut n = 0;
    while text.len() < SIZE {
        if n > 0 {
            text.push(',');
        }
        text.push_str(&item(n));
        n += 1;
    }
    text.push(']');
    text
}

fn scenarios() -> Vec<(&'static str, String)> {
    let words = "the quick brown fox jumps over the lazy dog ".repeat(40);
    vec![
        ("text", array(|_| format!("\"{words}\""))),
        (
            "escaped strings",
            array(|_| format!("\"{}\"", "line\\n\\\"quoted\\\" \\u00e9 ".repeat(40))),
        ),
        (
            "objects",
            array(|n| format!(r#"{{"id":{n},"name":"run","ok":true,"tags":["a","b"]}}"#)),
        ),
        ("floats", array(|n| format!("{n}.{:06}e-3", n % 977))),
        ("small integers", array(|n| (n % 1_000).to_string())),
    ]
}

fn main() {
    println!("| Shape | MB/s |\n| --- | --- |");
    for (name, text) in scenarios() {
        let started = Instant::now();
        let mut rounds = 0_u32;
        while started.elapsed() < Duration::from_secs(2) {
            let value = orrery_core::json::parse(black_box(&text)).unwrap();
            black_box(serde_json::to_string(&value).unwrap());
            rounds += 1;
        }
        let bytes = text.len() as f64 * f64::from(rounds);
        let mut row = String::new();
        write!(
            row,
            "| {name} | {:.0} |",
            bytes / started.elapsed().as_secs_f64() / 1e6
        )
        .unwrap();
        println!("{row}");
    }
}
