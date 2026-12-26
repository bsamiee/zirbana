use core::iter;
use std::env;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() {
    let gnu_link_args = env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|abi| abi == "gnu").then_some("cargo::rustc-link-arg=-Wl,--compress-debug-sections=zstd,-z,pack-relative-relocs");
    iter::once("cargo::rerun-if-changed=build.rs").chain(gnu_link_args).for_each(|line| println!("{line}"));
}
