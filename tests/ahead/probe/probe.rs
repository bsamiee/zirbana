//! The pure half of readiness: the create body of the helper that probes a container's `{ http }` or `{ tcp }` from inside its network namespace,
//! and the rule that reads what that helper's `curl` returned, with no Docker, no clock, and no helper run.
//!
//! Written ahead of its code from `DESIGN.md` section 08.2 row [04] and the lines below it, decisions [47], [211], [212], [213], [221] to [225],
//! [359], [377], [379], and [381] of its section 16, and the picks of `research/phase-05-plan.md` section 04.3 rows [01] to [03] and [06], with the
//! probes of its section 05.2 rows [04] and [05]. The interface these tests call, in `zirbana_planner::probe`, over `bollard_stubs::models`:
//! - `helper(backend: &Name, container: &zirbana_document::Container<zirbana_resolver::Keep>) -> Option<Helper>`: the helper that probes one resolved
//!   container of `local`, where its `ready` is `{ http }` or `{ tcp }`, and `None` for `{ exec }`, `notify`, and no `ready`
//! - `Helper { body: ContainerCreateBody, probe: Probe }`, deriving `Debug`, `Clone`, and `PartialEq`
//! - `Probe::{Http, Tcp}`, fieldless, deriving `Debug`, `Clone`, `Copy`, and `PartialEq`: which rule reads the helper's outcome
//! - `verdict(probe: Probe, exit: i64, written: &str) -> Verdict`: the outcome of a helper that exited with `exit`, Docker's `StatusCode` of
//!   `wait_container`, after its `curl` wrote `written` to standard output
//! - `Verdict::{Passed, Failed, Pending}`, deriving `Debug` and `PartialEq`, `Pending` naming a try that neither passed nor failed: not yet
//!
//! The helper's body is compared whole but for its command, which is compared as curl reads it: its program first, its URL last, and each flag with
//! the value after it in one order, since no line orders curl's flags. A `{ http }` command is every flag of section 04.3 row [02], and a `{ tcp }`
//! command is checked for the flags its rule reads alone.
//!
//! Owed elsewhere, and tested nowhere here:
//! - A `{ http }` with no port on a container that states none (decision [224]), which `resolved` refuses as `Unhonored` by Docker, tested in
//!   `resolver.rs`, so no such container reaches `helper`
//! - A daemon's probe at `127.0.0.1` through `hyper` (decision [225]), the driver's own
//! - The fetch of the helper's image, its create, start, wait, and removal, the end of `within`, and the removal of the helper when the probed container
//!   exits (section 04.3 row [04]): live cases of the driver slice
//!
//! Left open by the specs and the picks, and tested nowhere here:
//! - The count `<n>` of `--retry` for a `within` of a fraction of a second, and how `--retry-max-time` writes it, since curl takes whole seconds: the
//!   rows below state whole seconds alone, and take `<n>` as `within` in seconds, one try each second of decision [223]
//! - How the `{ tcp }` helper tries each second, since curl's `--retry` retries the exit 28 that passes it, so neither its own retries nor a loop is
//!   picked; and whether it writes the received bytes to `/dev/null`, so a server's greeting stays out of what `verdict` reads
//! - A `{ tcp }` helper that exits 0 or 56 after a connection the server accepted and closed, which decision [223] passes and section 04.3 row [03] names
//! - A path holding `[`, `]`, `{`, or `}`, which `HttpPath` admits and curl reads as a glob unless `--globoff` is passed
//! - Where the helper's pin sits: decision [223] names `crates/drivers/src/docker/probe.pin`, and this body is the planner's, so the rows hold its
//!   reference as a literal of the rule `Rule::Reference` states

use core::error::Error;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use proptest::prelude::{prop_assert_eq, proptest};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_document::{Container, Document, DocumentError, decoded};
use zirbana_planner::probe::{Helper, Probe, Verdict, helper, verdict};
use zirbana_resolver::{Keep, System, resolved};
use zirbana_types::Ready;

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// `curlimages/curl:8.23.0` of 2026-10-28 by its digest (`phase-05-plan.md` 04.3[01]), written as `Rule::Reference` writes an image by digest.
const PIN: &str = "curlimages/curl@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", ENGINE).as_bytes()) }

/// A document of a backend whose `local` holds this one container, decoded.
fn document(backend: &str, container: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{ENGINE}","backend":"{backend}","local":{{"containers":[{container}]}}}}"#).as_bytes())
}

/// The one container the resolver gives a document on Linux: the only place the suite names the resolver's output.
fn container(document: &Document) -> Result<Container<Keep>, Box<dyn Error>> {
    let resources = resolved(document, System::Linux).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))?;
    <[Container<Keep>; 1]>::try_from(resources.containers).map(|[container]| container).map_err(|containers| format!("{} containers where one is declared", containers.len()).into())
}

/// The helper of the container `search` of image `<image>` of backend `tools` whose `keep.ready` is this value.
fn search(ready: &str) -> Result<Option<Helper>, Box<dyn Error>> {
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

/// Every flag of an `{ http }` helper whose `within` is this count of seconds (`phase-05-plan.md` 04.3[02]).
fn http(seconds: &str) -> Flags {
    flags(&[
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
    assert_eq!(helper.probe, Probe::Http, "DESIGN [223]: the `{{ http }}` rule reads its outcome");
    let want = (beside("tools"), "curl".to_owned(), http("60"), "http://127.0.0.1:8080/health".to_owned());
    // DESIGN [212], [213], [223], and [377]: pinned, in `container:<name>`, removed at its exit, labelled `probe`, `curl` as its `Cmd`; DESIGN [211]:
    // its log driver; DESIGN [222]: 60 seconds; DESIGN [379]: nothing else; `phase-05-plan.md` 04.3[02] and [06]: HTTP to loopback.
    assert_eq!(split(&helper.body)?, want, "helper of `{{ http: ':8080/health' }}`");
    Ok(())
}

#[test]
fn tcp_probe_of_the_full_golden_document_is_one_curl_helper_that_writes_its_connect_time() -> Result<(), Box<dyn Error>> {
    let document = golden(include_str!("../fixtures/local-full/document.json"))?;
    let helper = helper(&document.backend, &container(&document)?).ok_or("no helper for `{ tcp: 7700 }`")?;
    assert_eq!(helper.probe, Probe::Tcp, "DESIGN [223]: the `{{ tcp }}` rule reads its outcome");
    let (rest, program, read, url) = split(&helper.body)?;
    assert_eq!((rest, program, url), (beside("tools"), "curl".to_owned(), "telnet://127.0.0.1:7700".to_owned()), "DESIGN [223], `phase-05-plan.md` 04.3[03]");
    // DESIGN [223]: a 1 second timeout per try; `phase-05-plan.md` 04.3[03]: the connect time the rule reads.
    for pair in flags(&[("--max-time", Some("1")), ("--write-out", Some("%{time_connect}"))]) {
        assert!(read.contains(&pair), "flag {pair:?} in {read:?}");
    }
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
fn http_port_path_and_time_reach_the_command_of_its_helper(#[case] ready: &str, #[case] seconds: &str, #[case] url: &str) -> Result<(), Box<dyn Error>> {
    let helper = search(ready)?.ok_or_else(|| format!("no helper for {ready}"))?;
    // `phase-05-plan.md` 04.3[02] and [06], DESIGN [223]: the path as written after loopback and its port, and `within` in seconds.
    assert_eq!(split(&helper.body)?, (beside("tools"), "curl".to_owned(), http(seconds), url.to_owned()), "ready: {ready}");
    Ok(())
}

#[rstest]
#[case::tools("tools")]
#[case::shop("shop")]
fn helper_names_the_probed_container_of_its_backend(#[case] backend: &str) -> Result<(), Box<dyn Error>> {
    let document = document(backend, r#"{"id":"container:search","image":"<image>","keep":{"ready":{"tcp":8080}}}"#)?;
    let helper = helper(&document.backend, &container(&document)?).ok_or("no helper for `{ tcp: 8080 }`")?;
    // DESIGN [213]: the probed container is `zirbana.<backend>.local.<name>`; DESIGN [212]: every helper's project is `probe`, whatever its backend.
    assert_eq!(split(&helper.body)?.0, beside(backend), "backend {backend}");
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

// --- [VERDICT]

#[rstest]
// `--fail` exits 0 on an answer below 400, a redirect among them, since none is followed (DESIGN [223]).
#[case::http_answered(Probe::Http, 0, "", Verdict::Passed)]
// `--fail` exits 22 on an answer of 400 or above (`research/ready-probes.md` 04.3[08]).
#[case::http_refused_by_its_answer(Probe::Http, 22, "", Verdict::Failed)]
// curl tries until `--retry-max-time`, so a helper exits on a pass or once `within` ends: exit 7 after four seconds (`phase-05-plan.md` 05.2[05]).
#[case::http_port_refused_until_its_time_ended(Probe::Http, 7, "", Verdict::Failed)]
#[case::http_unanswered_until_its_time_ended(Probe::Http, 28, "", Verdict::Failed)]
// `telnet://` holds an accepted connection open until `--max-time`, so an open port exits 28 with a connect time (`phase-05-plan.md` 05.2[04]).
#[case::tcp_accepted(Probe::Tcp, 28, "0.000412", Verdict::Passed)]
#[case::tcp_accepted_in_the_least_time_curl_writes(Probe::Tcp, 28, "0.000001", Verdict::Passed)]
#[case::tcp_accepted_at_the_end_of_its_second(Probe::Tcp, 28, "0.999999", Verdict::Passed)]
// No connection within the try's second: neither the pass nor the refusal of `phase-05-plan.md` 04.3[03].
#[case::tcp_neither_accepted_nor_refused(Probe::Tcp, 28, "0.000000", Verdict::Pending)]
#[case::tcp_refused(Probe::Tcp, 7, "0.000000", Verdict::Failed)]
fn helper_outcome_is_read_by_the_rule_of_its_probe(#[case] probe: Probe, #[case] exit: i64, #[case] written: &str, #[case] want: Verdict) {
    assert_eq!(verdict(probe, exit, written), want, "DESIGN [223], `phase-05-plan.md` 04.3[03]: {probe:?} exited {exit} after writing `{written}`");
}

// --- [PROPERTIES]

proptest! {
    /// Every stated port and path reaches the helper's URL as loopback, that port, and the path as written, and every whole count of seconds of
    /// `within` reaches `--retry` and `--retry-max-time` as that count (`phase-05-plan.md` 04.3[02] and [06], DESIGN [223]).
    #[test]
    fn every_port_path_and_whole_second_reaches_the_http_helper(port in 1_u16..=65_535, path in "/[a-z0-9._~-]{0,12}(/[a-z0-9._~-]{1,8}){0,2}", seconds in 1_u32..=86_400) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let helper = search(&format!(r#"{{"http":":{port}{path}","within":"{seconds}s"}}"#)).map_err(failed)?.ok_or_else(|| TestCaseError::fail("no helper"))?;
        let (rest, program, read, url) = split(&helper.body).map_err(failed)?;
        prop_assert_eq!((rest, program, read), (beside("tools"), "curl".to_owned(), http(&seconds.to_string())));
        prop_assert_eq!(url, ["http://127.0.0.1:", &port.to_string(), &path].concat());
    }

    /// An `{ http }` helper passes exactly when it exits 0, whatever it wrote, since `--fail` and `--retry-all-errors` leave every other exit to the
    /// end of `within` (DESIGN [223], `phase-05-plan.md` 04.3[02]).
    #[test]
    fn http_helper_passes_on_exit_zero_alone(exit in -1_i64..=255, written in "[ -~]{0,16}") {
        prop_assert_eq!(verdict(Probe::Http, exit, &written), if exit == 0 { Verdict::Passed } else { Verdict::Failed }, "exit {}, written `{}`", exit, written);
    }

    /// A `{ tcp }` helper that exits 28 after any connect time above zero, as curl writes it in microseconds, has passed (`phase-05-plan.md` 04.3[03]).
    #[test]
    fn tcp_helper_with_any_connect_time_passes(microseconds in 1_u32..=999_999) {
        let written = format!("0.{microseconds:06}");
        prop_assert_eq!(verdict(Probe::Tcp, 28, &written), Verdict::Passed, "written `{}`", written);
    }
}
