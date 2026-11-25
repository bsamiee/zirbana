//! The pure half of readiness: the create body of the helper that probes a container's `{ http }` or `{ tcp }` from inside its network namespace,
//! with no Docker, no clock, and no helper run.
//!
//! Written ahead of its code from `DESIGN.md` section 08.2 row [04] and the lines below it, decisions [47], [211], [212], [213], [221] to [225],
//! [359], [377], [379], [381], and [408] to [410] of its section 16, and the picks of `research/phase-05-plan.md` section 04.3 rows [01] to [03],
//! [06], and [08], with the trials of `research/ready-probes.md` section 02 rows [18] to [26]. The interface these tests call, in
//! `zirbana_planner::docker`, over `bollard_stubs::models`:
//! - `wanted(project: &str, container: &zirbana_document::Container<zirbana_resolver::Keep>, base: ContainerCreateBody, system: Os, digest: &str,
//!   deadline: Option<Timestamp>)`, whose `helper: Option<ContainerCreateBody>` is the helper that probes one resolved container of `local`, where
//!   its `ready` is `{ http }` or `{ tcp }`, and `None` for `{ exec }`; `parts.rs` holds the helper of a part's container
//!
//! Each helper's command is compared whole: one loop of `sh` that tries its probe each second, since curl's own retries pass an answer of 503 whose
//! `Retry-After` outlasts `--retry-max-time` with exit 0 (`quay.io/curl/curl` 8.23.0 of the pin, run 2026-11-25). A helper passes on exit 0 and
//! fails on any other, which the driver reads from `wait_container` (decision [410]), so no function here reads an outcome.
//!
//! Owed elsewhere, and tested nowhere here:
//! - A `{ http }` with no port on a container that states none (decision [224]), which `resolved` refuses as `Unhonored` by Docker, and `notify` on
//!   a container (section 08.2 row [04]), each tested in `resolver.rs`, so no such container reaches `wanted`
//! - No helper for a container with no `ready`, which `docker.rs` tests through the bare golden document's `Wanted` whole
//! - A daemon's probe at `127.0.0.1` through `hyper` (decision [225]), the driver's own
//! - The pull of the helper's image, which `docker.rs` tests among a plan's pulls, its create, the wait sent after its start, its removal when the
//!   probed container exits (decision [410]), and the pass rule over each port kind of `research/ready-probes.md` section 02 row [20]: live cases of
//!   `live-tests/tests/ready_holds_until_the_probe_passes.rs`

use core::iter;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HostConfig};
use proptest::prelude::{prop_assert_eq, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_planner::docker::{project, wanted};
use zirbana_types::Os;

use crate::docker::{Failure, PIN, document, logs, nanoseconds, resolved_of};

/// The helper of the one container of a backend's `local`, written as a document writes it, on a system, whatever its image's digest.
fn helped(backend: &str, row: &str, system: Os) -> Result<Option<ContainerCreateBody>, Failure> {
    let document = document(backend, row)?;
    Ok(wanted(&project(&document.backend), &resolved_of(&document, system)?, ContainerCreateBody::default(), system, "sha256:unread", None)?.helper)
}

/// The helper on a system of the container `search` of image `<image>` of backend `tools` whose `keep.ready` is this value.
fn search(ready: &str, system: Os) -> Result<Option<ContainerCreateBody>, Failure> { helped("tools", &format!(r#"{{"id":"container:search","image":"<image>","keep":{{"ready":{ready}}}}}"#), system) }

/// The loop every helper runs, its seconds as `$0` and its probe as the arguments after them, each tried once a second until it passes or the
/// seconds end, exiting with the probe's last code (decisions [408] and [409]).
pub(crate) const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";

/// The body every helper of the container `zirbana.<backend>.local.<name>` holds beside its command.
fn beside(backend: &str, name: &str) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(PIN.to_owned()),
        labels: Some(HashMap::from([("zirbana.project".to_owned(), "probe".to_owned())])),
        host_config: Some(HostConfig { network_mode: Some(format!("container:zirbana.{backend}.local.{name}")), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

/// The whole body of a helper of `search` of backend `tools` running the loop for this count of seconds over this probe.
fn looped(seconds: &str, probe: &[&str]) -> ContainerCreateBody {
    ContainerCreateBody { cmd: Some(iter::chain(["sh", "-c", LOOP, seconds], probe.iter().copied()).map(str::to_owned).collect()), ..beside("tools", "search") }
}

/// A `{ tcp }` helper of `search` of backend `tools` probing this port for this count of seconds: `BusyBox`'s `nc -z` (decision [409]).
fn tcp(port: &str, seconds: &str) -> ContainerCreateBody { looped(seconds, &["nc", "-z", "-w", "1", "127.0.0.1", port]) }

/// A `{ http }` helper of `search` of backend `tools` asking this URL for this count of seconds: one `curl` of a second a try, failing on an
/// answer of 400 or more, a path's glob characters as written (decision [408]).
pub(crate) fn http(seconds: &str, url: &str) -> ContainerCreateBody { looped(seconds, &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", url]) }

// --- [HELPER]

#[rstest]
// DESIGN [212], [213], [223], and [377]: pinned, in `container:<name>`, labelled `probe` and never removing itself, a loop of `curl` as its `Cmd`; DESIGN [211]:
// its log driver; DESIGN [222]: 60 seconds; DESIGN [379]: nothing else; DESIGN [408] and `phase-05-plan.md` 04.3[06]: HTTP to loopback.
#[case::default_time(r#"{"http":":8080/health"}"#, "60", "http://127.0.0.1:8080/health")]
// DESIGN [408]: whole seconds rounded up, since the loop counts the seconds `date +%s` reads, and a day counts 24 hours (`Duration` of
// `zirbana_types`), a unit the property below never writes.
#[case::a_nanosecond_past_a_day(r#"{"http":":8080/health","within":"1d 1ns"}"#, "86401", "http://127.0.0.1:8080/health")]
fn http_port_path_and_time_reach_the_command_of_its_helper(#[case] ready: &str, #[case] seconds: &str, #[case] url: &str) -> Result<(), Failure> {
    // DESIGN [408], `phase-05-plan.md` 04.3[06]: the path as written after loopback and its port, and `within` in seconds.
    assert_eq!(search(ready, Os::Linux)?, Some(http(seconds, url)), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::default_time(r#"{"tcp":8080}"#, "8080", "60")]
// DESIGN [409]: whole seconds rounded up, past the day the property below draws at most.
#[case::a_nanosecond_past_a_day(r#"{"tcp":7700,"within":"1d 1ns"}"#, "7700", "86401")]
fn tcp_port_and_time_reach_the_loop_of_its_helper(#[case] ready: &str, #[case] port: &str, #[case] seconds: &str) -> Result<(), Failure> {
    // DESIGN [409]: `within` in seconds as `$0` of the loop and the port last; DESIGN [222]: 60 seconds unless `within` states another.
    assert_eq!(search(ready, Os::Linux)?, Some(tcp(port, seconds)), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::search_of_tools("tools", "search")]
#[case::cache_of_shop("shop", "cache")]
fn helper_names_the_probed_container_of_its_backend(#[case] backend: &str, #[case] name: &str) -> Result<(), Failure> {
    let helper = helped(backend, &format!(r#"{{"id":"container:{name}","image":"<image>","keep":{{"ready":{{"tcp":8080}}}}}}"#), Os::Linux)?;
    // DESIGN [213]: the probed container is `zirbana.<backend>.local.<name>`; DESIGN [212]: every helper's project is `probe`, whatever its backend.
    assert_eq!(helper.map(|body| ContainerCreateBody { cmd: None, ..body }), Some(beside(backend, name)), "container {name} of backend {backend}");
    Ok(())
}

#[rstest]
#[case::port_of_its_container(r#"{"http":"/health"}"#, "http://127.0.0.1:8080/health")]
#[case::port_of_its_probe(r#"{"http":":9090/health"}"#, "http://127.0.0.1:9090/health")]
fn http_probe_asks_its_own_port_and_the_port_of_its_container_where_it_names_none(#[case] ready: &str, #[case] url: &str) -> Result<(), Failure> {
    let helper = helped("tools", &format!(r#"{{"id":"container:search","image":"<image>","port":8080,"keep":{{"ready":{ready}}}}}"#), Os::Linux)?;
    // DESIGN [224]: the `port` of its container, where the probe names none.
    assert_eq!(helper, Some(http("60", url)), "ready {ready} of a container on port 8080");
    Ok(())
}

#[test]
fn exec_probe_is_a_health_check_and_takes_no_helper() -> Result<(), Failure> {
    // DESIGN [221]: `{ exec }` is Docker's health check, waited on as `healthy`.
    assert_eq!(search(r#"{"exec":["search","--check"],"within":"30s"}"#, Os::Linux)?, None, "ready: `{{ exec }}`");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Every stated port and path reaches the helper's URL as loopback, that port, and the path as written, a query, an escape, and the glob
    /// characters `--globoff` keeps among them (`research/ready-probes.md` 02[24]), and every `within` reaches the loop as its count of seconds
    /// rounded up, a whole count drawn as often as any time, in one body on every system (DESIGN [408], `phase-05-plan.md` 04.3[06]).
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

    /// Every stated port and every `within` reach the loop of a `{ tcp }` helper as its two arguments, the time in seconds rounded up, in one body on
    /// every system (DESIGN [409]).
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
