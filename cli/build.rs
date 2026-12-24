use core::iter;
use std::env;

fn main() {
    let packed = env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|library| library == "gnu").then_some("cargo::rustc-link-arg=-Wl,--compress-debug-sections=zstd,-z,pack-relative-relocs");
    iter::once("cargo::rerun-if-changed=build.rs").chain(packed).for_each(|line| println!("{line}"));
}
