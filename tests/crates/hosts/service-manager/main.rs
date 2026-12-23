#![feature(deref_patterns)]

// --- [MODULES] -------------------------------------------------------------------------

mod fixtures;
mod launchd;
#[cfg(target_os = "macos")]
mod offline;
mod plan;
mod readiness;
mod schedule;
mod status;
mod systemd;
