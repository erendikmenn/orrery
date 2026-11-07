//! Rebuilds a release binary when the UI changes. `rust-embed` reads
//! `ui/dist` at compile time in release builds, and cargo does not know that.
//! Debug builds read it at run time, so they need nothing here.

#![allow(clippy::print_stdout)]

use std::path::Path;

const INDEX: &str = "../../ui/dist/index.html";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo:rerun-if-changed=../../ui/dist");
        if !Path::new(INDEX).exists() {
            println!(
                "cargo:warning=ui/dist/index.html is missing, so this binary serves no UI; \
                 run `pnpm --dir ui build` first"
            );
        }
    }
}
