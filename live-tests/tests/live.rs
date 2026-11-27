#![feature(deref_patterns, error_reporter, exit_status_error)]

mod apply_brings_docker_to_local;
#[cfg(target_os = "macos")]
mod baseline_converges;
mod bases_build_an_app;
mod bucket_lock_refuses_a_second_holder;
mod docker_answers_at_the_named_version;
mod docker_installs_on_linux;
mod fixture_gives_each_test_a_database;
mod floor_keeps_pace_with_a_held_snapshot;
mod guest_starts_under_its_home;
mod here;
mod image_builds_over_grpc;
mod launchd_keeps_a_job;
mod lima_alone_runs_docker;
mod plan_reads_the_secret_store;
mod plan_sees_a_hand_change;
mod ready_holds_until_the_probe_passes;
mod registry_reaches_a_machine;
mod registry_read_answers_a_pull;
mod session_outlives_its_caller;
mod signed_pull_reaches_the_daemon;
mod snapshot_equals_git;
#[cfg(target_os = "macos")]
mod ssh_holds_a_bare_machine;
mod ssh_reaches_docker_on_a_machine;
mod store_locks_a_unit;
mod supervisor_carries_out_a_plan;
mod support;
mod systemd_keeps_a_unit;
mod tend_sweeps_this_computer;
mod traffic_renews_a_deadline;
mod up_serves_an_app;
