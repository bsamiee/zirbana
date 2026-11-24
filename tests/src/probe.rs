//! The pure half of readiness: the create body of the helper that probes a container's `{ http }` or `{ tcp }` from inside its network namespace,
//! with no Docker, no clock, and no helper run.
//!
//! Written ahead of its code from `DESIGN.md` section 08.2 row [04] and the lines below it, decisions [47], [211], [212], [213], [221] to [225],
//! [359], [377], [379], [381], and [408] to [410] of its section 16, and the picks of `research/phase-05-plan.md` section 04.3 rows [01] to [03],
//! [06], and [08], with the trials of `research/ready-probes.md` section 02 rows [18] to [26]. The interface these tests call, in
//! `zirbana_planner::probe`, over `bollard_stubs::models`:
//! - `helper(backend: &Name, container: &zirbana_document::Container<zirbana_resolver::Keep>) -> Option<ContainerCreateBody>`: the helper that probes
//!   one resolved container of `local`, where its `ready` is `{ http }` or `{ tcp }`, and `None` for `{ exec }`, `notify`, and no `ready`
//!
//! A `{ http }` command is compared as curl reads it, its program first, its URL last, and each flag with the value after it in one order, since no
//! line orders curl's flags, and a `{ tcp }` command is compared whole. A helper passes on exit 0 and fails on any other, which the driver reads from
//! `wait_container` (decision [410]), so no function here reads an outcome.
//!
//! Owed elsewhere, and tested nowhere here:
//! - A `{ http }` with no port on a container that states none (decision [224]), which `resolved` refuses as `Unhonored` by Docker, tested in
//!   `resolver.rs`, so no such container reaches `helper`
//! - A daemon's probe at `127.0.0.1` through `hyper` (decision [225]), the driver's own
//! - The fetch of the helper's image, its create, the wait sent before its start, its removal when the probed container exits (decision [410]), and
//!   the pass rule over each port kind of `research/ready-probes.md` section 02 row [20]: live cases of `live-tests/tests/ready_holds_until_the_probe_passes.rs`

use core::error::Error;
use core::num::NonZero;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use proptest::prelude::{prop_assert_eq, proptest};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_document::{Container, Document, DocumentError, decoded};
use zirbana_planner::probe::helper;
use zirbana_resolver::{Keep, Os, resolved};
use zirbana_types::{HttpProbe, Ready};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `curlimages/curl:8.23.0` of 2026-10-28 by its digest (`phase-05-plan.md` 04.3[01]), written as `Rule::Reference` writes an image by digest.
const PIN: &str = "curlimages/curl@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

/// The loop of decision [409], its port as `$0` and its seconds as `$1`.
const TCP: &str = "end=$(($(date +%s)+$1)); until nc -z -w 1 127.0.0.1 $0; do [ $(date +%s) -lt $end ] || exit 1; sleep 1; done";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", VERSION).as_bytes()) }

/// A document of a backend whose `local` holds this one container, decoded.
fn document(backend: &str, container: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{VERSION}","backend":"{backend}","local":{{"containers":[{container}]}}}}"#).as_bytes())
}

/// The one container the resolver gives a document on Linux: the only place the suite names the resolver's output.
fn container(document: &Document) -> Result<Container<Keep>, Box<dyn Error>> {
    let resources = resolved(document, Os::Linux).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))?;
    <[Container<Keep>; 1]>::try_from(resources.containers).map(|[container]| container).map_err(|containers| format!("{} containers where one is declared", containers.len()).into())
}

/// The helper of the container `search` of image `<image>` of backend `tools` whose `keep.ready` is this value.
fn search(ready: &str) -> Result<Option<ContainerCreateBody>, Box<dyn Error>> {
    let document = document("tools", &format!(r#"{{"id":"container:search","image":"<image>","keep":{{"ready":{ready}}}}}"#))?;
    Ok(helper(&document.backend, &container(&document)?))
}

/// Each flag of a command with the value after it, a value being an argument that starts with no `-`, in one order, each repeat kept.
type Flags = Vec<(String, Option<String>)>;

/// Flags as a row writes them, in the order `split` gives.
fn flags(pairs: &[(&str, Option<&str>)]) -> Flags {
    let mut flags = pairs.iter().map(|(flag, value)| ((*flag).to_owned(), value.map(str::to_owned))).collect::<Vec<_>>();
    flags.sort();
    flags
}

/// A helper's body with its command taken out, and that command as curl reads it: its program, its flags, and its URL.
fn split(body: &ContainerCreateBody) -> Result<(ContainerCreateBody, String, Flags, String), Box<dyn Error>> {
    let command = body.cmd.clone().unwrap_or_default();
    let [program, between @ .., url] = command.as_slice() else { return Err(format!("no program and URL in the command {command:?}").into()) };
    let mut tokens = between.iter().peekable();
    let mut read = Vec::new();
    while let Some(flag) = tokens.next() {
        read.push((flag.clone(), tokens.next_if(|next| !next.starts_with('-')).cloned()));
    }
    read.sort();
    Ok((ContainerCreateBody { cmd: None, ..body.clone() }, program.clone(), read, url.clone()))
}

/// The body every helper of the container `zirbana.<backend>.local.search` holds beside its command.
fn beside(backend: &str) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(PIN.to_owned()),
        labels: Some(HashMap::from([("zirbana.project".to_owned(), "probe".to_owned())])),
        host_config: Some(HostConfig {
            network_mode: Some(format!("container:zirbana.{backend}.local.search")),
            auto_remove: Some(true),
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    }
}

/// The whole body of a `{ tcp }` helper of backend `tools` probing this port for this count of seconds (decision [409]).
fn tcp(port: &str, seconds: &str) -> ContainerCreateBody { ContainerCreateBody { cmd: Some(["sh", "-c", TCP, port, seconds].map(str::to_owned).to_vec()), ..beside("tools") } }

/// Every flag of an `{ http }` helper whose `within` is this count of seconds (decision [408]).
fn http(seconds: &str) -> Flags {
    flags(&[
        ("--globoff", None),
        ("--fail", None),
        ("--silent", None),
        ("--output", Some("/dev/null")),
        ("--max-time", Some("1")),
        ("--retry", Some(seconds)),
        ("--retry-delay", Some("1")),
        ("--retry-all-errors", None),
        ("--retry-max-time", Some(seconds)),
    ])
}

// --- [HELPER]

#[test]
fn http_probe_is_one_curl_helper_in_the_namespace_of_its_container() -> Result<(), Box<dyn Error>> {
    let helper = search(r#"{"http":":8080/health"}"#)?.ok_or("no helper for `{ http }`")?;
    let want = (beside("tools"), "curl".to_owned(), http("60"), "http://127.0.0.1:8080/health".to_owned());
    // DESIGN [212], [213], [223], and [377]: pinned, in `container:<name>`, removed at its exit, labelled `probe`, `curl` as its `Cmd`; DESIGN [211]:
    // its log driver; DESIGN [222]: 60 seconds; DESIGN [379]: nothing else; DESIGN [408] and `phase-05-plan.md` 04.3[06]: HTTP to loopback.
    assert_eq!(split(&helper)?, want, "helper of `{{ http: ':8080/health' }}`");
    Ok(())
}

#[test]
fn tcp_probe_of_the_full_golden_document_is_one_loop_of_nc() -> Result<(), Box<dyn Error>> {
    let document = golden(include_str!("../fixtures/local-full/document.json"))?;
    // DESIGN [409]: the loop of BusyBox's `nc` in the pinned image's `sh`, with the port and the 30 seconds `within` of the golden document states.
    assert_eq!(helper(&document.backend, &container(&document)?), Some(tcp("7700", "30")), "helper of `{{ tcp: 7700, within: '30s' }}`");
    Ok(())
}

#[rstest]
#[case::path_alone(r#"{"http":":8080/"}"#, "60", "http://127.0.0.1:8080/")]
#[case::lowest_port(r#"{"http":":1/health"}"#, "60", "http://127.0.0.1:1/health")]
#[case::highest_port(r#"{"http":":65535/health"}"#, "60", "http://127.0.0.1:65535/health")]
#[case::query_as_written(r#"{"http":":9100/metrics?full=1"}"#, "60", "http://127.0.0.1:9100/metrics?full=1")]
#[case::escape_as_written(r#"{"http":":9100/a%20b"}"#, "60", "http://127.0.0.1:9100/a%20b")]
#[case::one_second(r#"{"http":":8080/health","within":"1s"}"#, "1", "http://127.0.0.1:8080/health")]
#[case::thirty_seconds(r#"{"http":":8080/health","within":"30s"}"#, "30", "http://127.0.0.1:8080/health")]
#[case::an_hour_and_a_half(r#"{"http":":8080/health","within":"1h 30m"}"#, "5400", "http://127.0.0.1:8080/health")]
// A day counts 24 hours (`Duration` of `zirbana_types`).
#[case::one_day(r#"{"http":":8080/health","within":"1d"}"#, "86400", "http://127.0.0.1:8080/health")]
// DESIGN [408]: whole seconds rounded up, since curl reads a time below a millisecond as no limit.
#[case::half_a_second(r#"{"http":":8080/health","within":"500ms"}"#, "1", "http://127.0.0.1:8080/health")]
#[case::a_second_and_a_half(r#"{"http":":8080/health","within":"1500ms"}"#, "2", "http://127.0.0.1:8080/health")]
// DESIGN [408]: `--globoff` keeps the path as written, and curl encodes `{` and `}` itself (`research/ready-probes.md` 02[24]).
#[case::glob_characters_as_written(r#"{"http":":8080/a[1]{b}"}"#, "60", "http://127.0.0.1:8080/a[1]{b}")]
fn http_port_path_and_time_reach_the_command_of_its_helper(#[case] ready: &str, #[case] seconds: &str, #[case] url: &str) -> Result<(), Box<dyn Error>> {
    let helper = search(ready)?.ok_or_else(|| format!("no helper for {ready}"))?;
    // DESIGN [408], `phase-05-plan.md` 04.3[06]: the path as written after loopback and its port, and `within` in seconds.
    assert_eq!(split(&helper)?, (beside("tools"), "curl".to_owned(), http(seconds), url.to_owned()), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::default_time(r#"{"tcp":8080}"#, "8080", "60")]
#[case::lowest_port(r#"{"tcp":1}"#, "1", "60")]
#[case::highest_port(r#"{"tcp":65535}"#, "65535", "60")]
#[case::an_hour_and_a_half(r#"{"tcp":7700,"within":"1h 30m"}"#, "7700", "5400")]
// DESIGN [409]: whole seconds rounded up.
#[case::a_quarter_second(r#"{"tcp":7700,"within":"250ms"}"#, "7700", "1")]
fn tcp_port_and_time_reach_the_loop_of_its_helper(#[case] ready: &str, #[case] port: &str, #[case] seconds: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [409]: the port as `$0` and `within` in seconds as `$1` of the loop; DESIGN [222]: 60 seconds unless `within` states another.
    assert_eq!(search(ready)?, Some(tcp(port, seconds)), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::tools("tools")]
#[case::shop("shop")]
fn helper_names_the_probed_container_of_its_backend(#[case] backend: &str) -> Result<(), Box<dyn Error>> {
    let document = document(backend, r#"{"id":"container:search","image":"<image>","keep":{"ready":{"tcp":8080}}}"#)?;
    let helper = helper(&document.backend, &container(&document)?).map(|body| ContainerCreateBody { cmd: None, ..body });
    // DESIGN [213]: the probed container is `zirbana.<backend>.local.<name>`; DESIGN [212]: every helper's project is `probe`, whatever its backend.
    assert_eq!(helper, Some(beside(backend)), "backend {backend}");
    Ok(())
}

#[rstest]
#[case::exec(r#"{"exec":["true"]}"#)]
#[case::exec_with_its_time(r#"{"exec":["search","--check"],"within":"30s"}"#)]
fn exec_probe_is_a_health_check_and_takes_no_helper(#[case] ready: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [221]: `{ exec }` is Docker's health check, waited on as `healthy`.
    assert_eq!(search(ready)?, None, "ready: {ready}");
    Ok(())
}

#[test]
fn container_with_no_ready_takes_no_helper() -> Result<(), Box<dyn Error>> {
    let document = golden(include_str!("../fixtures/local-bare/document.json"))?;
    // DESIGN 08.2[04]: ready once started.
    assert_eq!(helper(&document.backend, &container(&document)?), None, "the bare golden document");
    Ok(())
}

#[test]
fn notify_takes_no_helper() -> Result<(), Box<dyn Error>> {
    // `resolved` refuses `notify` on a container (DESIGN 08.2[04]), so the row sets it on a resolved container by hand.
    let document = golden(include_str!("../fixtures/local-bare/document.json"))?;
    let resolved = container(&document)?;
    let notify = Container { keep: Keep { ready: Some(Ready::Notify), ..resolved.keep }, ..resolved };
    assert_eq!(helper(&document.backend, &notify), None, "DESIGN 08.2[04]: `notify` is systemd's word, and no helper hears it");
    Ok(())
}

#[test]
fn http_probe_naming_no_port_asks_the_port_of_its_container() -> Result<(), Box<dyn Error>> {
    // `resolved` refuses a `{ http }` that names no port on any container, so the row sets one on a resolved container by hand.
    let document = golden(include_str!("../fixtures/local-bare/document.json"))?;
    let resolved = container(&document)?;
    let asking = Container { port: NonZero::new(8080), keep: Keep { ready: Some(Ready::Http(HttpProbe { http: "/health".parse()?, .. })), ..resolved.keep }, ..resolved };
    let helper = helper(&document.backend, &asking).ok_or("no helper for `{ http: '/health' }`")?;
    // DESIGN [224]: the `port` of its container.
    assert_eq!(split(&helper)?, (beside("tools"), "curl".to_owned(), http("60"), "http://127.0.0.1:8080/health".to_owned()), "helper of `{{ http: '/health' }}` on port 8080");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Every stated port and path reaches the helper's URL as loopback, that port, and the path as written, and every whole count of seconds of
    /// `within` reaches `--retry` and `--retry-max-time` as that count (DESIGN [408], `phase-05-plan.md` 04.3[06]).
    #[test]
    fn every_port_path_and_whole_second_reaches_the_http_helper(
        port in 1_u16..=65_535,
        path in "/[a-z0-9._~\\[\\]{}-]{0,12}(/[a-z0-9._~\\[\\]{}-]{1,8}){0,2}",
        seconds in 1_u32..=86_400,
    ) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let helper = search(&format!(r#"{{"http":":{port}{path}","within":"{seconds}s"}}"#)).map_err(failed)?.ok_or_else(|| TestCaseError::fail("no helper"))?;
        let (rest, program, read, url) = split(&helper).map_err(failed)?;
        prop_assert_eq!((rest, program, read), (beside("tools"), "curl".to_owned(), http(&seconds.to_string())));
        prop_assert_eq!(url, ["http://127.0.0.1:", &port.to_string(), &path].concat());
    }

    /// Every stated port and every whole count of seconds of `within` reach the loop of a `{ tcp }` helper as its two arguments (DESIGN [409]).
    #[test]
    fn every_port_and_whole_second_reaches_the_tcp_loop(port in 1_u16..=65_535, seconds in 1_u32..=86_400) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let helper = search(&format!(r#"{{"tcp":{port},"within":"{seconds}s"}}"#)).map_err(failed)?;
        prop_assert_eq!(helper, Some(tcp(&port.to_string(), &seconds.to_string())));
    }
}
