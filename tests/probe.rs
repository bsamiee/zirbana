use core::time::Duration;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HealthConfig, HostConfig};
use rstest::rstest;
use zirbana_docker::{Gate, Label, helper, tried};
use zirbana_document::Os;

use crate::body::{Failure, PIN, logs, search};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn words(probe: &[&str]) -> Vec<String> { probe.iter().copied().map(str::to_owned).collect() }

// --- [GATES]

#[rstest]
#[case::no_ready("", None)]
#[case::exec_within_left_out(r#","keep":{"ready":{"exec":["search","--check"]}}"#, Some(Duration::from_secs(60)))]
#[case::exec_within_a_second(r#","keep":{"ready":{"exec":["search","--check"],"within":"1s"}}"#, Some(Duration::from_secs(1)))]
#[case::tcp_within_part_of_a_second(r#","keep":{"ready":{"tcp":7700,"within":"500ms"}}"#, Some(Duration::from_millis(500)))]
#[case::http_within_105_days(r#","port":8080,"keep":{"ready":{"http":"/health","within":"105d"}}"#, Some(Duration::from_hours(2520)))]
fn every_container_turns_off_dockers_health_check_and_gates_its_start_on_its_ready_for_its_within(#[case] fields: &str, #[case] gated: Option<Duration>) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    assert_eq!((wanted.body.healthcheck, wanted.gate.map(|Gate { within, probe: _ }| within.into())), (Some(unchecked()), gated), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::exec_in_its_own_container(r#"{"exec":["search","--check"]}"#, Duration::from_millis(5500), &["search", "--check"])]
#[case::tcp_bounded_by_the_whole_seconds_left_rounded_up(r#"{"tcp":7700}"#, Duration::from_millis(5500), &["nc", "-z", "-w", "6", "127.0.0.1", "7700"])]
#[case::tcp_one_nanosecond_past_whole_seconds(r#"{"tcp":7700}"#, Duration::new(59, 1), &["nc", "-z", "-w", "60", "127.0.0.1", "7700"])]
#[case::http_at_its_containers_port(
    r#"{"http":"/health"}"#,
    Duration::from_secs(7),
    &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "7", "http://127.0.0.1:8080/health"]
)]
#[case::http_at_its_own_port_with_a_query(
    r#"{"http":":7700/live?full=1"}"#,
    Duration::new(86_400, 1_000),
    &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "86401", "http://127.0.0.1:7700/live?full=1"]
)]
fn each_try_runs_its_probe_bounded_by_what_is_left_of_its_within(#[case] ready: &str, #[case] left: Duration, #[case] probe: &[&str]) -> Result<(), Failure> {
    let wanted = search(&format!(r#","port":8080,"keep":{{"ready":{ready}}}"#), Os::Linux)?;
    let tries = wanted.gate.map(|Gate { within: _, probe: stated }| Vec::from(tried(&stated, left)));
    assert_eq!(tries, Some(words(probe)), "`{ready}` with {left:?} left");
    Ok(())
}

#[rstest]
#[case::part_of_a_second_rounded_up(Duration::from_millis(5500), "6")]
#[case::one_nanosecond_past_whole_seconds(Duration::new(59, 1), "60")]
#[case::whole_seconds(Duration::from_secs(7), "7")]
fn helper_joins_the_probed_namespace_runs_no_health_check_and_sleeps_out_the_time_left_in_whole_seconds(#[case] left: Duration, #[case] seconds: &str) {
    let want = ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(words(&["sleep", seconds])),
        healthcheck: Some(unchecked()),
        labels: Some(HashMap::from([(Label::Project.to_string(), "helper".to_owned())])),
        host_config: Some(HostConfig { network_mode: Some("container:zirbana.tools.local.search".to_owned()), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    assert_eq!(helper("zirbana.tools.local.search", left), want, "{left:?} left of its gate");
}
