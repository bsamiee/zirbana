mod guest;

use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::{ContainerConfig, ContainerInspectResponse, RestartPolicyNameEnum};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use zirbana::literal;
use zirbana_deployment::containers::declared;
use zirbana_deployment::ownership::project;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::{ContainerSpec, Gateway};
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_registry::PinnedImage;

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

const SEARCH: &str = "zirbana.tools.local.search";

const TWO_DAYS: &str = r#","command":["sleep","300"],"lifetime":{"expiring":{"time":"2d"}}"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(hours: i64) -> Timestamp { Timestamp::constant(1_795_514_400, 0) + SignedDuration::from_hours(hours) }

fn specified(fields: &str, now: Timestamp, observed: &[ContainerInspectResponse], records: &BTreeMap<String, Deadline>) -> Result<ContainerSpec, Box<dyn Error>> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:search","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, Os::Linux, &NativeNames::default()).map_err(|refusals| format!("{refusals:?}"))?;
    let container = resources.containers.first().ok_or("the declared container")?;
    let owner = project(&literal!(Name, "tools"), &literal!(Name, "local"));
    Ok(declared(&owner, container, Gateway::Bridge(Ipv4Addr::LOCALHOST.into()), &PinnedImage::parse(IMAGE)?, now, (observed, records))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::another_command(TWO_DAYS, SEARCH, &[], None, Some(18))]
#[case::renewed_since_it_was_made(TWO_DAYS, SEARCH, &[], Some(("held", 30)), Some(30))]
#[case::shortened_since_it_was_made(TWO_DAYS, SEARCH, &[], Some(("held", 5)), Some(5))]
#[case::a_record_of_another_container(TWO_DAYS, SEARCH, &[], Some(("other", 5)), Some(18))]
#[case::a_label_that_holds_no_time(TWO_DAYS, SEARCH, &[("zirbana.deadline", "soon")], None, Some(48))]
#[case::another_policy(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#, SEARCH, &[], None, Some(48))]
#[case::another_name(TWO_DAYS, "zirbana.tools.local.other", &[], None, Some(48))]
#[case::another_project(TWO_DAYS, SEARCH, &[("zirbana.project", "shop.local")], None, Some(48))]
#[case::a_container_that_stays(r#","command":["sleep","300"]"#, SEARCH, &[], Some(("held", 5)), None)]
fn a_container_ends_when_the_one_it_replaces_would_have(
    #[case] fields: &str,
    #[case] name: &str,
    #[case] labels: &[(&str, &str)],
    #[case] record: Option<(&str, i64)>,
    #[case] want: Option<i64>,
) -> Result<(), Box<dyn Error>> {
    let earlier = specified(r#","lifetime":{"expiring":{"time":"2d"}}"#, at(-30), &[], &BTreeMap::new())?;
    let labels = earlier.labels()?.into_iter().chain(labels.iter().map(|(label, value)| ((*label).to_owned(), (*value).to_owned()))).collect();
    let held = ContainerInspectResponse {
        id: Some("held".to_owned()),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { labels: Some(labels), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    };
    let decoded = |(id, hours): (&str, i64)| Deadline::decode(Path::new(id), format!(r#"{{"at":"{}","accepted":0}}"#, at(hours)).as_bytes()).map(|deadline| (id.to_owned(), deadline));
    let records = record.map(decoded).into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
    let ends = specified(fields, at(0), &[held], &records)?.labels()?.remove("zirbana.deadline");
    assert_eq!(ends, want.map(|hours| at(hours).to_string()));
    Ok(())
}

#[rstest]
#[case::three_starts(3, RestartPolicyNameEnum::ON_FAILURE, 2)]
#[case::one_start(1, RestartPolicyNameEnum::NO, 0)]
fn a_container_that_fails_starts_as_often_as_it_declares(#[case] attempts: u32, #[case] policy: RestartPolicyNameEnum, #[case] again: i64) -> Result<(), Box<dyn Error>> {
    let spec = specified(&format!(r#","keep":{{"start":"manual","restart":"on-failure","attempts":{attempts}}}"#), at(0), &[], &BTreeMap::new())?;
    let restart = spec.body.host_config.and_then(|host| host.restart_policy).ok_or("the container states no restart policy")?;
    assert_eq!((restart.name, restart.maximum_retry_count), (Some(policy), Some(again)));
    Ok(())
}
