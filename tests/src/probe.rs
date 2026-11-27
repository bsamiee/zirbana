use core::iter;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HealthConfig, HostConfig};
use rstest::rstest;
use zirbana_planner::docker::Label;
use zirbana_types::Os;

use crate::docker::{Failure, PIN, logs, search};

// --- [CONSTANTS] -----------------------------------------------------------------------

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn helper(seconds: &str, probe: &[&str]) -> ContainerCreateBody {
    const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";
    ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(iter::chain(["sh", "-c", LOOP, seconds], probe.iter().copied()).map(str::to_owned).collect()),
        labels: Some(HashMap::from([(Label::Project.to_string(), "probe".to_owned())])),
        host_config: Some(HostConfig { network_mode: Some("container:zirbana.tools.local.search".to_owned()), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

pub(crate) fn http(seconds: &str, url: &str) -> ContainerCreateBody { helper(seconds, &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", url]) }

// --- [GATES]

#[rstest]
#[case::within_left_out(r#","keep":{"ready":{"exec":["search","--check"]}}"#, 60_000_000_000)]
#[case::part_of_a_second(r#","keep":{"ready":{"exec":["search","--check"],"within":"1500ms"}}"#, 1_500_000_000)]
#[case::two_to_the_fifty_third_less_one_nanosecond(r#","keep":{"ready":{"exec":["search","--check"],"within":"104d 5h 59m 59s 254ms 740us 991ns"}}"#, 9_007_199_254_740_991)]
fn exec_probe_is_a_health_check_whose_start_period_is_its_within_and_takes_no_helper(#[case] fields: &str, #[case] start_period: i64) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    let test = Some(["CMD", "search", "--check"].map(str::to_owned).into());
    let check = HealthConfig { test, interval: Some(30_000_000_000), timeout: Some(5_000_000_000), retries: Some(3), start_period: Some(start_period), start_interval: Some(1_000_000_000) };
    assert_eq!((wanted.body.healthcheck, wanted.helper), (Some(check), None), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::within_left_out(r#","keep":{"ready":{"tcp":8080}}"#, "60", "8080")]
#[case::part_of_a_second_rounded_up(r#","keep":{"ready":{"tcp":7700,"within":"1500ms"}}"#, "2", "7700")]
fn tcp_probe_is_a_helper_looping_nc_on_its_port_for_its_within_in_whole_seconds(#[case] fields: &str, #[case] seconds: &str, #[case] port: &str) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    assert_eq!((wanted.body.healthcheck, wanted.helper), (None, Some(helper(seconds, &["nc", "-z", "-w", "1", "127.0.0.1", port]))), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::port_of_its_probe_over_its_container(r#","port":8080,"keep":{"ready":{"http":":9090/health"}}"#, "60", "http://127.0.0.1:9090/health")]
#[case::port_of_its_container(r#","port":8080,"keep":{"ready":{"http":"/health"}}"#, "60", "http://127.0.0.1:8080/health")]
#[case::query_and_a_nanosecond_past_a_day(r#","keep":{"ready":{"http":":7700/live?full=1","within":"1d 1ns"}}"#, "86401", "http://127.0.0.1:7700/live?full=1")]
fn http_probe_is_a_helper_looping_curl_on_its_address_for_its_within_in_whole_seconds(#[case] fields: &str, #[case] seconds: &str, #[case] url: &str) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    assert_eq!((wanted.body.healthcheck, wanted.helper), (None, Some(http(seconds, url))), "fields: {fields}");
    Ok(())
}
