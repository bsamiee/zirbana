use core::iter;
use std::env;

fn main() {
    let compressed = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|system| system == "linux").then_some("cargo::rustc-link-arg=-Wl,--compress-debug-sections=zstd");
    iter::once("cargo::rerun-if-changed=build.rs").chain(compressed).for_each(|line| println!("{line}"));
}
