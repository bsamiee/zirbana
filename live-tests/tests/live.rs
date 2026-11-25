//! The live cases that build alike, one binary of them in place of a binary each, as `tests/testsuite/main.rs` of Cargo and
//! `crates/uv/tests/it/main.rs` of uv hold theirs: each module is one trial or concern, and its cases run as `<module>::<case>`.
//!
//! The cases of `here` reach nothing outside their own process, a socket of their own, a stand-in program, or a temporary folder, so the gate
//! runs them beside every other test (`.config/nextest.toml`), and `cargo nextest run -P live` runs every case.

#![feature(deref_patterns, error_reporter, exit_status_error)]

mod apply_brings_docker_to_local;
mod baseline_converges;
mod bases_build_an_app;
mod bucket_lock_refuses_a_second_holder;
mod docker_answers_at_the_named_version;
mod docker_installs_on_linux;
mod fixture_gives_each_test_a_database;
mod guest_starts_under_its_home;
mod here;
mod image_builds_over_grpc;
mod launchd_keeps_a_job;
mod lima_alone_runs_docker;
mod plan_reads_the_secret_store;
mod plan_sees_a_hand_change;
mod ready_holds_until_the_probe_passes;
mod registry_reaches_a_machine;
mod session_outlives_its_caller;
mod snapshot_equals_git;
mod ssh_holds_a_bare_machine;
mod ssh_reaches_docker_on_a_machine;
mod store_locks_a_unit;
mod supervisor_carries_out_a_plan;
mod support;
mod systemd_keeps_a_unit;
mod tend_sweeps_this_computer;
mod traffic_renews_a_deadline;
mod up_serves_an_app;
