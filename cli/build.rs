use core::iter;
use std::env;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() {
    let linker = |variable: &str, wanted: &str, arguments: &'static str| env::var(variable).is_ok_and(|value| value == wanted).then_some(arguments);
    let arguments = [
        linker("CARGO_CFG_TARGET_OS", "linux", "cargo::rustc-link-arg=-Wl,--build-id=sha1"),
        linker("CARGO_CFG_TARGET_ENV", "gnu", "cargo::rustc-link-arg=-Wl,--compress-debug-sections=zstd,-z,pack-relative-relocs"),
    ];
    iter::once("cargo::rerun-if-changed=build.rs").chain(arguments.into_iter().flatten()).for_each(|line| println!("{line}"));
}
