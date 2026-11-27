use core::iter;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HostConfig};
use proptest::prelude::{prop_assert_eq, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_planner::docker::{project, wanted};
use zirbana_types::Os;

use crate::docker::{Failure, PIN, document, logs, nanoseconds, resolved_of};

fn helped(backend: &str, row: &str, system: Os) -> Result<Option<ContainerCreateBody>, Failure> {
    let document = document(backend, row)?;
    Ok(wanted(&project(&document.backend), &resolved_of(&document, system)?, ContainerCreateBody::default(), system, "sha256:unread", None)?.helper)
}

fn search(ready: &str, system: Os) -> Result<Option<ContainerCreateBody>, Failure> { helped("tools", &format!(r#"{{"id":"container:search","image":"<image>","keep":{{"ready":{ready}}}}}"#), system) }

pub(crate) const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";

fn beside(backend: &str, name: &str) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(PIN.to_owned()),
        labels: Some(HashMap::from([("zirbana.project".to_owned(), "probe".to_owned())])),
        host_config: Some(HostConfig { network_mode: Some(format!("container:zirbana.{backend}.local.{name}")), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

fn looped(seconds: &str, probe: &[&str]) -> ContainerCreateBody {
    ContainerCreateBody { cmd: Some(iter::chain(["sh", "-c", LOOP, seconds], probe.iter().copied()).map(str::to_owned).collect()), ..beside("tools", "search") }
}

fn tcp(port: &str, seconds: &str) -> ContainerCreateBody { looped(seconds, &["nc", "-z", "-w", "1", "127.0.0.1", port]) }

pub(crate) fn http(seconds: &str, url: &str) -> ContainerCreateBody { looped(seconds, &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", url]) }

// --- [HELPER]

#[rstest]
#[case::default_time(r#"{"http":":8080/health"}"#, "60", "http://127.0.0.1:8080/health")]
#[case::a_nanosecond_past_a_day(r#"{"http":":8080/health","within":"1d 1ns"}"#, "86401", "http://127.0.0.1:8080/health")]
fn http_port_path_and_time_reach_the_command_of_its_helper(#[case] ready: &str, #[case] seconds: &str, #[case] url: &str) -> Result<(), Failure> {
    assert_eq!(search(ready, Os::Linux)?, Some(http(seconds, url)), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::default_time(r#"{"tcp":8080}"#, "8080", "60")]
#[case::a_nanosecond_past_a_day(r#"{"tcp":7700,"within":"1d 1ns"}"#, "7700", "86401")]
fn tcp_port_and_time_reach_the_loop_of_its_helper(#[case] ready: &str, #[case] port: &str, #[case] seconds: &str) -> Result<(), Failure> {
    assert_eq!(search(ready, Os::Linux)?, Some(tcp(port, seconds)), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::search_of_tools("tools", "search")]
#[case::cache_of_shop("shop", "cache")]
fn helper_names_the_probed_container_of_its_backend(#[case] backend: &str, #[case] name: &str) -> Result<(), Failure> {
    let helper = helped(backend, &format!(r#"{{"id":"container:{name}","image":"<image>","keep":{{"ready":{{"tcp":8080}}}}}}"#), Os::Linux)?;
    assert_eq!(helper.map(|body| ContainerCreateBody { cmd: None, ..body }), Some(beside(backend, name)), "container {name} of backend {backend}");
    Ok(())
}

#[rstest]
#[case::port_of_its_container(r#"{"http":"/health"}"#, "http://127.0.0.1:8080/health")]
#[case::port_of_its_probe(r#"{"http":":9090/health"}"#, "http://127.0.0.1:9090/health")]
fn http_probe_asks_its_own_port_and_the_port_of_its_container_where_it_names_none(#[case] ready: &str, #[case] url: &str) -> Result<(), Failure> {
    let helper = helped("tools", &format!(r#"{{"id":"container:search","image":"<image>","port":8080,"keep":{{"ready":{ready}}}}}"#), Os::Linux)?;
    assert_eq!(helper, Some(http("60", url)), "ready {ready} of a container on port 8080");
    Ok(())
}

#[test]
fn exec_probe_is_a_health_check_and_takes_no_helper() -> Result<(), Failure> {
    assert_eq!(search(r#"{"exec":["search","--check"],"within":"30s"}"#, Os::Linux)?, None, "ready: `{{ exec }}`");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn every_port_path_and_time_reaches_the_http_helper(
        port in 1_u16..=65_535,
        path in "/[a-z0-9._~\\[\\]{}%-]{0,12}(/[a-z0-9._~\\[\\]{}%-]{1,8}){0,2}(\\?[a-z0-9=&%]{1,8})?",
        nanoseconds in nanoseconds(),
        system in select(&[Os::Macos, Os::Linux]),
    ) {
        let helper = search(&format!(r#"{{"http":":{port}{path}","within":"{nanoseconds}ns"}}"#), system)?;
        let url = ["http://127.0.0.1:", &port.to_string(), &path].concat();
        prop_assert_eq!(helper, Some(http(&nanoseconds.div_ceil(1_000_000_000).to_string(), &url)));
    }

    #[test]
    fn every_port_and_time_reaches_the_tcp_loop(
        port in 1_u16..=65_535,
        nanoseconds in nanoseconds(),
        system in select(&[Os::Macos, Os::Linux]),
    ) {
        let helper = search(&format!(r#"{{"tcp":{port},"within":"{nanoseconds}ns"}}"#), system)?;
        prop_assert_eq!(helper, Some(tcp(&port.to_string(), &nanoseconds.div_ceil(1_000_000_000).to_string())));
    }
}
