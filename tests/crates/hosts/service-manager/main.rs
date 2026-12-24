#![feature(default_field_values, deref_patterns)]

// --- [MODULES] -------------------------------------------------------------------------

mod fixtures;
mod launchd;
mod logs;
#[cfg(target_os = "macos")]
mod offline;
mod plan;
mod readiness;
mod schedule;
mod status;
mod systemd;
