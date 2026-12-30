use core::error::Error;

use toml::Table;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> Result<(), Box<dyn Error>> {
    let pinned = include_str!("../../../rust-toolchain.toml").parse::<Table>()?;
    let channel = pinned.get("toolchain").and_then(|toolchain| toolchain.get("channel")?.as_str()).ok_or("`rust-toolchain.toml` names no channel")?;
    println!("cargo::rerun-if-changed=build.rs\ncargo::rustc-env=RUST_TOOLCHAIN={channel}");
    Ok(())
}
