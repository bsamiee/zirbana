//! The deadline of an expiring container: the labels its create body carries, the deadline a recreate carries from the container it replaces, and a
//! renewal by the bytes the container received between two sweeps, each from values a driver read, with no clock, no file, and no Docker.
//!
//! Written ahead of its code from `DESIGN.md` section 11, decisions [212], [214], [218], [226] to [228], and [432] of its section 16, and
//! `research/phase-05-plan.md` section 03 row [07] and section 04.7. The Docker plan's `wanted` takes the deadline as an argument its caller
//! computes (the plan's 04.7 row [01]): the held label on a recreate, and the instant of the create plus the stated time on a create. The interface
//! these tests call:
//! - `zirbana_planner::docker::wanted(backend: &Name, container: &Container<Keep>, system: System, digest: &str, deadline: Option<Timestamp>) ->
//!   Result<Wanted, _>`: the landed function with one more argument, the deadline of an expiring container, which its create body carries as the
//!   label `zirbana.deadline`, an RFC 3339 instant in UTC (decision [226]), beside `zirbana.time`, its stated time in jiff's friendly form, where
//!   `renew` is stated (decision [212]); `tests/src/docker.rs` passes `None` at each of its calls once this lands
//! - `zirbana_planner::docker::carried(backend: &Name, container: &Container<Keep>, observed: &[ContainerInspectResponse], now: Timestamp) ->
//!   Result<Option<Timestamp>, jiff::Error>`: the deadline `wanted` takes: none for a container that is not expiring, the `zirbana.deadline` label
//!   of the held container of its name where one is held and the label reads as an RFC 3339 instant, and `now` plus its stated time otherwise
//!   (decision [432]), failing past the last instant
//! - `zirbana_planner::supervisor::Record { deadline: Timestamp, received: u64 }`: the deadline file, `{ "deadline": <RFC 3339>, "received":
//!   <bytes> }` (the plan's 04.7 row [02]), deriving `Debug`, `Clone`, `PartialEq`, `Eq`, `Serialize`, and `Deserialize`
//! - `zirbana_planner::supervisor::renewal(record: Option<&Record>, deadline: Timestamp, container: &ContainerSummary, stats:
//!   &ContainerStatsResponse, now: Timestamp) -> Result<Option<Record>, jiff::Error>`: the record a sweep writes for a container renewed by
//!   `activity`, from its deadline file where one is held, the deadline of its label, its `zirbana.time` label, and a one-shot `stats` (decision
//!   [228]): with no file, the label's deadline and the bytes received, summed over its networks; with a file, none where the container has no
//!   network or those bytes are at most 16 KiB above the record's, the record's deadline with those bytes where they are below it, and otherwise
//!   the deadline `renewed(record.deadline, now, time)` gives with those bytes, or none where `renewed` gives none; failing where `zirbana.time`
//!   does not read as a duration
//! - `Own::Deadline { name }` returns to `Own` with this slice, `kept` placing it at `deadlines/<name>` of the engine's folder (decision [226])
//!
//! `renewed` has its own tests in `tests/src/supervisor.rs`, and no test here repeats its arithmetic: each renewal row reads one side of it. Expiry
//! of a deadline is the sweep's, in `tests/ahead/tend/tend.rs`.
//!
//! Left open by the specs and the accepted picks, and tested nowhere here:
//! - A first sweep of a container with no network in its `stats`, which decision [228] neither records nor renews
//! - A network whose `rx_bytes` is absent, and a sum of received bytes past `u64::MAX`
//! - A deadline given to a container that is not expiring, and none given to an expiring one
//! - The text of a deadline holding a fraction of a second, which RFC 3339 writes with any count of digits

use core::error::Error;
use core::slice;
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{Timestamp, ToSpan as _};
use rstest::rstest;
use zirbana_document::{Container, Document, DocumentError, Scope, decoded};
use zirbana_planner::docker::{Change, Wanted, carried, planned, wanted};
use zirbana_planner::supervisor::{Own, Record, kept, renewal};
use zirbana_resolver::{Keep, Resources, System, resolved};
use zirbana_types::Name;

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A digest a pull of `<image>` gave, written by hand.
const DIGEST: &str = "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

/// The container `search` of backend `tools`, expiring two days after it is made.
const EXPIRING: &str = r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d"}}}"#;

/// The container `search` of backend `tools`, expiring two days after it is made and renewed by traffic.
const RENEWED: &str = r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d","renew":"activity"}}}"#;

/// 2026-11-26T10:00:00Z, as seconds since the epoch.
const NOV_26: Timestamp = Timestamp::constant(1_795_687_200, 0);

/// 2027-01-01T00:00:00Z, as seconds since the epoch.
const NEW_YEAR: Timestamp = Timestamp::constant(1_798_761_600, 0);

/// A document of backend `tools` whose `local` holds this one container, decoded.
fn document(container: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"containers":[{container}]}}}}"#).as_bytes()) }

/// The one container `resolved` gives a document on Linux: the one place the suite builds a resolved container, and it reads no field of one.
fn container(container: &str) -> Result<Container<Keep>, Box<dyn Error>> {
    let Resources { containers, daemons: _, instances: _ } =
        resolved(&document(container)?, System::Linux).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    <[Container<Keep>; 1]>::try_from(containers).map(|[container]| container).map_err(|containers| format!("{} containers where the document declares one", containers.len()).into())
}

/// What the driver wants for a container of backend `tools` on Linux, pulled at `DIGEST`, with a deadline.
fn wanted_of(stated: &str, deadline: Option<Timestamp>) -> Result<Wanted, Box<dyn Error>> { Ok(wanted(&Name::try_new("tools")?, &container(stated)?, System::Linux, DIGEST, deadline)?) }

/// The value of one label a body carries, where it carries one.
fn label<'body>(body: &'body ContainerCreateBody, key: &str) -> Option<&'body str> { body.labels.as_ref()?.get(key).map(String::as_str) }

/// The container Docker holds once it creates the wanted body and the engine renames it, its name after Docker's `/`.
fn holding(wanted: &Wanted) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(format!("id-{}", wanted.name)),
        name: Some(format!("/{}", wanted.name)),
        config: Some(ContainerConfig { image: wanted.body.image.clone(), labels: wanted.body.labels.clone(), ..ContainerConfig::default() }),
        host_config: wanted.body.host_config.clone(),
        ..ContainerInspectResponse::default()
    }
}

/// A held container under a Docker name, carrying these labels alone.
fn held(name: &str, labels: &[(&str, &str)]) -> ContainerInspectResponse {
    let labels = labels.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
    ContainerInspectResponse { name: Some(format!("/{name}")), config: Some(ContainerConfig { labels: Some(labels), ..ContainerConfig::default() }), ..ContainerInspectResponse::default() }
}

/// A listed container renewed by `activity` whose `zirbana.time` label holds this text (decision [212]).
fn summary(time: &str) -> ContainerSummary {
    let labels = [("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity"), ("zirbana.time", time)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), labels: Some(labels.into_iter().collect()), ..ContainerSummary::default() }
}

/// A one-shot `stats` of a container: no networks, or each network with the bytes it received and sent.
fn stats(networks: Option<&[(&str, u64, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|networks| {
        networks.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: Some(*received), tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

// --- [LABEL]

#[rstest]
#[case::two_days_ahead(EXPIRING, NOV_26, "2026-11-26T10:00:00Z")]
#[case::at_a_year_start(EXPIRING, NEW_YEAR, "2027-01-01T00:00:00Z")]
#[case::renewed_by_activity(RENEWED, NOV_26, "2026-11-26T10:00:00Z")]
fn expiring_container_carries_its_deadline_as_an_rfc3339_label_in_utc(#[case] stated: &str, #[case] deadline: Timestamp, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let wanted = wanted_of(stated, Some(deadline))?;
    assert_eq!(label(&wanted.body, "zirbana.deadline"), Some(want), "DESIGN [212], [226]: container {stated}, deadline {}", deadline.as_second());
    Ok(())
}

#[rstest]
#[case::stable(r#"{"id":"container:search","image":"<image>"}"#)]
#[case::ephemeral(r#"{"id":"container:search","image":"<image>","lifetime":"ephemeral"}"#)]
fn container_that_is_not_expiring_carries_no_deadline_label(#[case] stated: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [212]: `deadline` where it applies, which is an expiring container alone.
    assert_eq!(label(&wanted_of(stated, None)?.body, "zirbana.deadline"), None, "container {stated}");
    Ok(())
}

#[rstest]
#[case::renewed_by_activity(r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m","renew":"activity"}}}"#, Some("1h 30m"))]
// Nothing reads the time of a container no traffic renews, so no label holds it (DESIGN [212]).
#[case::not_renewed(r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m"}}}"#, None)]
fn renewed_container_carries_its_time_as_a_label(#[case] stated: &str, #[case] want: Option<&str>) -> Result<(), Box<dyn Error>> {
    assert_eq!(label(&wanted_of(stated, Some(NOV_26))?.body, "zirbana.time"), want, "DESIGN [212]: container {stated}");
    Ok(())
}

#[test]
fn deadline_sits_in_a_label_outside_the_create_body_and_its_config_hash() -> Result<(), Box<dyn Error>> {
    let (first, second) = (wanted_of(EXPIRING, Some(NOV_26))?, wanted_of(EXPIRING, Some(NEW_YEAR))?);
    assert_ne!(label(&first.body, "zirbana.deadline"), label(&second.body, "zirbana.deadline"), "two deadlines reach two labels");
    // DESIGN [214]: labels sit outside the hash, so the deadline changes neither the body Docker fixes nor its hash.
    assert_eq!(label(&first.body, "zirbana.config-hash"), label(&second.body, "zirbana.config-hash"), "DESIGN [214]");
    assert_eq!(ContainerCreateBody { labels: None, ..first.body }, ContainerCreateBody { labels: None, ..second.body }, "DESIGN [214]: every field but labels");
    Ok(())
}

#[test]
fn held_container_whose_deadline_label_alone_differs_is_left_as_it_is() -> Result<(), Box<dyn Error>> {
    let (held, wanted) = (holding(&wanted_of(EXPIRING, Some(NOV_26))?), wanted_of(EXPIRING, Some(NEW_YEAR))?);
    // DESIGN [218], 07.1: a recreate follows the config-hash, image, lifetime, renew, and time labels alone.
    assert_eq!(planned(&Name::try_new("tools")?, &[wanted], &[held]), vec![Change::Unchanged { name: "zirbana.tools.local.search".to_owned() }], "DESIGN [218]");
    Ok(())
}

#[rstest]
// DESIGN [212], 07.1: a changed time changes the label the plan compares where `renew` is stated, so its deadline stays in force by a recreate.
#[case::renewed_by_activity(r#","renew":"activity""#, true)]
// The first deadline is all a time decides where no traffic renews (DESIGN [226]).
#[case::not_renewed("", false)]
fn held_container_whose_time_changed_is_recreated_where_renew_is_stated(#[case] renew: &str, #[case] recreated: bool) -> Result<(), Box<dyn Error>> {
    let stated = |time: &str| format!(r#"{{"id":"container:search","image":"<image>","lifetime":{{"expiring":{{"time":"{time}"{renew}}}}}}}"#);
    let held = holding(&wanted_of(&stated("1d"), Some(NOV_26))?);
    let deadline = carried(&Name::try_new("tools")?, &container(&stated("2d"))?, slice::from_ref(&held), "2026-11-25T12:00:00Z".parse()?)?;
    assert_eq!(deadline, Some(NOV_26), "DESIGN [226]: the held deadline carried, renew `{renew}`");
    let changes = planned(&Name::try_new("tools")?, &[wanted_of(&stated("2d"), deadline)?], &[held]);
    let want = if recreated { matches!(changes.as_slice(), [Change::Recreate(_)]) } else { changes == vec![Change::Unchanged { name: "zirbana.tools.local.search".to_owned() }] };
    assert!(want, "time 1d held, 2d wanted, renew `{renew}`: {changes:?}");
    Ok(())
}

// --- [CARRIED]

#[rstest]
// The first deadline is the instant of the create plus the stated time, in UTC (DESIGN [226]).
#[case::created_two_days_ahead(EXPIRING, vec![], "2026-11-24T10:00:00Z", Some("2026-11-26T10:00:00Z"))]
#[case::created_an_hour_and_a_half_ahead(
    r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m"}}}"#,
    vec![],
    "2026-11-24T10:00:00Z",
    Some("2026-11-24T11:30:00Z")
)]
// A recreate carries the deadline then in force, earlier or later than a fresh one would be (DESIGN [226]).
#[case::held_deadline_earlier_than_a_fresh_one(
    EXPIRING,
    vec![held("zirbana.tools.local.search", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T20:00:00Z",
    Some("2026-11-25T08:00:00Z")
)]
#[case::held_deadline_later_than_a_fresh_one(
    r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h"}}}"#,
    vec![held("zirbana.tools.local.search", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-30T00:00:00Z")])],
    "2026-11-24T20:00:00Z",
    Some("2026-11-30T00:00:00Z")
)]
// A held container is the one of its name, and another's deadline is not carried.
#[case::held_container_of_another_name(
    EXPIRING,
    vec![held("zirbana.tools.local.other", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T10:00:00Z",
    Some("2026-11-26T10:00:00Z")
)]
#[case::held_container_of_another_backend(
    EXPIRING,
    vec![held("zirbana.shop.local.search", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T10:00:00Z",
    Some("2026-11-26T10:00:00Z")
)]
// A held container made expiring from stable carries no deadline, so its recreate starts an expiring life (DESIGN [432]).
#[case::held_container_that_was_stable(
    EXPIRING,
    vec![held("zirbana.tools.local.search", &[("zirbana.lifetime", "stable")])],
    "2026-11-24T10:00:00Z",
    Some("2026-11-26T10:00:00Z")
)]
#[case::held_deadline_unreadable(
    EXPIRING,
    vec![held("zirbana.tools.local.search", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "soon")])],
    "2026-11-24T10:00:00Z",
    Some("2026-11-26T10:00:00Z")
)]
// DESIGN [212]: a deadline applies to an expiring container alone, whatever a held one carries.
#[case::stable(r#"{"id":"container:search","image":"<image>"}"#, vec![held("zirbana.tools.local.search", &[("zirbana.deadline", "2026-11-25T08:00:00Z")])], "2026-11-24T10:00:00Z", None)]
#[case::ephemeral(r#"{"id":"container:search","image":"<image>","lifetime":"ephemeral"}"#, vec![], "2026-11-24T10:00:00Z", None)]
fn deadline_a_container_carries_is_its_held_label_or_its_creation_plus_its_time(
    #[case] stated: &str,
    #[case] observed: Vec<ContainerInspectResponse>,
    #[case] now: Timestamp,
    #[case] want: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let want = want.map(str::parse::<Timestamp>).transpose()?;
    assert_eq!(carried(&Name::try_new("tools")?, &container(stated)?, &observed, now)?, want, "container {stated}, now {now}, observed {observed:?}");
    Ok(())
}

#[test]
fn deadline_past_the_last_instant_fails() -> Result<(), Box<dyn Error>> {
    let now = Timestamp::MAX.checked_sub(1.hour())?;
    assert!(carried(&Name::try_new("tools")?, &container(EXPIRING)?, &[], now).is_err(), "DESIGN [226]: two days after {now}");
    Ok(())
}

#[test]
fn recreate_of_an_expiring_container_carries_the_deadline_of_the_one_it_replaces() -> Result<(), Box<dyn Error>> {
    let backend = Name::try_new("tools")?;
    let held = holding(&wanted_of(EXPIRING, Some(NOV_26))?);
    let changed = r#"{"id":"container:search","image":"<image>","command":["search","--serve"],"lifetime":{"expiring":{"time":"2d"}}}"#;
    let deadline = carried(&backend, &container(changed)?, slice::from_ref(&held), "2026-11-25T12:00:00Z".parse()?)?;
    let changes = planned(&backend, &[wanted_of(changed, deadline)?], &[held]);
    let [Change::Recreate(recreated)] = changes.as_slice() else { return Err(format!("one recreate, got {changes:?}").into()) };
    // DESIGN [226]: a recreate for a changed config must not extend a lifetime.
    assert_eq!(label(&recreated.body, "zirbana.deadline"), Some("2026-11-26T10:00:00Z"), "DESIGN [226]: a command changed on 2026-11-25 at noon");
    Ok(())
}

// --- [RECORD]

#[rstest]
#[case::no_bytes_yet(r#"{"deadline":"2026-11-26T10:00:00Z","received":0}"#, Record { deadline: NOV_26, received: 0 })]
// `u64::MAX` bytes, the counter Docker's `rx_bytes` holds.
#[case::most_bytes(r#"{"deadline":"2027-01-01T00:00:00Z","received":18446744073709551615}"#, Record { deadline: NEW_YEAR, received: u64::MAX })]
fn deadline_file_holds_the_deadline_and_the_bytes_received(#[case] file: &str, #[case] want: Record) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::from_str::<Record>(file)?, want, "DESIGN [226], the plan's 04.7[02]: {file}");
    Ok(())
}

// --- [RENEWAL]

/// A deadline file of 2026-11-24T10:00:00Z, written when the container had received 1000 bytes, of a container renewed by one hour.
#[rstest]
// A container with no network is never renewed by traffic, its networks absent or empty (the plan's 04.7[03]).
#[case::networks_absent(None, "2026-11-24T09:30:00Z", None)]
#[case::networks_empty(Some(&[][..]), "2026-11-24T09:30:00Z", None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", 1000, 50)][..]), "2026-11-24T09:30:00Z", None)]
// The bytes of every network are summed: 600 and 400 are the 1000 of the record (DESIGN [228]).
#[case::bytes_unchanged_across_two_networks(Some(&[("zirbana.tools.local", 600, 50), ("bridge", 400, 50)][..]), "2026-11-24T09:30:00Z", None)]
// Sent bytes renew nothing, since a container that polls out would renew itself (DESIGN [228]).
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", 1000, 99_999)][..]), "2026-11-24T09:30:00Z", None)]
// One packet of 70 bytes reached an idle container on a bridge every few minutes (`research/this-computer.md` 04[21]).
#[case::an_idle_packet(Some(&[("zirbana.tools.local", 1070, 50)][..]), "2026-11-24T09:30:00Z", None)]
// "more than 16 KiB" above the record (DESIGN [228]): 16384 bytes above is none, and one byte past it renews.
#[case::at_the_floor(Some(&[("zirbana.tools.local", 17_384, 50)][..]), "2026-11-24T09:30:00Z", None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::past_the_floor_across_two_networks(
    Some(&[("zirbana.tools.local", 10_000, 50), ("bridge", 7_385, 50)][..]),
    "2026-11-24T09:30:00Z",
    Some(("2026-11-24T10:30:00Z", 17_385))
)]
// A restart starts the counters again, so a lower count is a new baseline that renews nothing (DESIGN [228]).
#[case::fewer_bytes(Some(&[("zirbana.tools.local", 200, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:00:00Z", 200)))]
// Now plus an hour is the deadline itself, which `renewed` writes nothing for (DESIGN [227]).
#[case::past_the_floor_while_the_deadline_is_an_hour_away(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:00:00Z", None)]
fn traffic_renews_a_deadline_when_the_bytes_received_pass_the_floor(
    #[case] networks: Option<&[(&str, u64, u64)]>,
    #[case] now: Timestamp,
    #[case] want: Option<(&str, u64)>,
) -> Result<(), Box<dyn Error>> {
    let record = Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 };
    let want = want.map(|(deadline, received)| deadline.parse().map(|deadline| Record { deadline, received })).transpose()?;
    assert_eq!(renewal(Some(&record), NOV_26, &summary("1h"), &stats(networks), now)?, want, "DESIGN [227], [228]: networks {networks:?}, now {now}");
    Ok(())
}

#[rstest]
// A first sweep records the label's deadline and the bytes its interface took as it came up, and renews nothing (DESIGN [228]).
#[case::bytes_of_an_interface_come_up(1432)]
#[case::bytes_past_any_floor(99_999)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] received: u64) -> Result<(), Box<dyn Error>> {
    let label: Timestamp = "2026-11-24T10:00:00Z".parse()?;
    let observed = renewal(None, label, &summary("1h"), &stats(Some(&[("zirbana.tools.local", received, 50)])), "2026-11-24T09:30:00Z".parse()?)?;
    assert_eq!(observed, Some(Record { deadline: label, received }), "DESIGN [228]: no deadline file, {received} bytes");
    Ok(())
}

#[test]
fn renewal_reads_its_time_from_the_label() -> Result<(), Box<dyn Error>> {
    let record = Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 };
    let want = Record { deadline: "2026-11-24T11:00:00Z".parse()?, received: 17_385 };
    let observed = renewal(Some(&record), NOV_26, &summary("1h 30m"), &stats(Some(&[("zirbana.tools.local", 17_385, 50)])), "2026-11-24T09:30:00Z".parse()?)?;
    // DESIGN [212], [227]: now plus the label's hour and a half.
    assert_eq!(observed, Some(want), "`zirbana.time` of `1h 30m`");
    assert!(renewal(Some(&record), NOV_26, &summary("soon"), &stats(Some(&[("zirbana.tools.local", 17_385, 50)])), "2026-11-24T09:30:00Z".parse()?).is_err(), "`zirbana.time` of `soon`");
    Ok(())
}

// --- [OWN_FILES]

#[test]
fn engine_keeps_a_renewed_deadline_under_its_folder() {
    let at = kept(Scope::User, Path::new("/Users/dev"), Own::Deadline { name: "zirbana.tools.local.search" });
    assert_eq!(at, PathBuf::from("/Users/dev/.zirbana/deadlines/zirbana.tools.local.search"), "DESIGN [205], [226]");
}
