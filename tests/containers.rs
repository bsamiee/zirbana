mod execution;
mod guest;

use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::io;

use bollard::models::{ContainerConfig, ContainerInspectResponse, HealthConfig, Network, NetworkSettings, RestartPolicy, RestartPolicyNameEnum};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::OciSpecError;
use rstest::rstest;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::declared;
use zirbana_deployment::ownership::project;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Project};
use zirbana_placement::PlanError;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_registry::{PinnedImage, RegistryError};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

pub(crate) const PROJECT: &str = "tools.local";

pub(crate) const BRIDGE: Ipv4Addr = Ipv4Addr::new(172, 17, 0, 1);

const SEARCH: &str = "zirbana.tools.local.search";

const NOW: Timestamp = Timestamp::constant(1_795_514_400, 0);

const EXPIRING: &str = r#","lifetime":{"expiring":{"time":"2d"}}"#;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Config(#[from] toml::de::Error),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error("{}", _0.first())]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Routes(#[from] zirbana_reverse_proxy::RouteError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Oci(#[from] OciSpecError),
    #[error(transparent)]
    Reference(#[from] oci_spec::distribution::ParseError),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

pub(crate) fn tools() -> Result<Project, Failure> { Ok(project(&Name::try_new("tools")?, &Name::try_new("local")?)) }

pub(crate) fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

pub(crate) fn row(name: &str, fields: &str, system: Os) -> Result<Container<Supervision<Start, Restart, NonZero<u16>>>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, system, &NativeNames::default()).map_err(Failure::Resolved)?;
    let [container] = <[Container<Supervision<Start, Restart, NonZero<u16>>>; 1]>::try_from(resources.containers).map_err(|containers| Failure::Containers(containers.len()))?;
    Ok(container)
}

pub(crate) fn pinned(image: &str) -> Result<PinnedImage, RegistryError> { PinnedImage::parse(image) }

fn spec_of(
    container: &Container<Supervision<Start, Restart, NonZero<u16>>>,
    system: Os,
    observed: &[ContainerInspectResponse],
    deadlines: &BTreeMap<String, Deadline>,
) -> Result<ContainerSpec, Failure> {
    let gateway = match system {
        Os::Linux => Gateway::Bridge(BRIDGE.into()),
        Os::Macos => Gateway::Native,
    };
    Ok(declared(&tools()?, container, gateway, &pinned(IMAGE)?, NOW, (observed, deadlines))?)
}

pub(crate) fn search(fields: &str, system: Os) -> Result<ContainerSpec, Failure> { spec_of(&row("search", fields, system)?, system, &[], &BTreeMap::new()) }

pub(crate) fn holding(spec: &ContainerSpec) -> Result<ContainerInspectResponse, DockerError> {
    let ContainerSpec { name, image, body, .. } = spec;
    Ok(ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        image: Some(image.digest.to_string()),
        config: Some(ContainerConfig {
            image: Some(image.digest.to_string()),
            labels: Some(spec.labels()?),
            env: body.env.clone(),
            cmd: body.cmd.clone(),
            entrypoint: body.entrypoint.clone(),
            user: body.user.clone(),
            working_dir: body.working_dir.clone(),
            healthcheck: Some(HealthConfig { start_period: Some(60_000_000_000), start_interval: Some(250_000_000), ..HealthConfig::default() }),
            stop_signal: body.stop_signal.clone(),
            stop_timeout: body.stop_timeout,
            ..ContainerConfig::default()
        }),
        host_config: body.host_config.clone(),
        network_settings: Some(NetworkSettings { networks: body.networking_config.as_ref().and_then(|config| config.endpoints_config.clone()), ..NetworkSettings::default() }),
        ..ContainerInspectResponse::default()
    })
}

pub(crate) fn owned() -> Network {
    Network {
        name: Some("zirbana.tools.local".to_owned()),
        id: Some("project-bridge".to_owned()),
        driver: Some("bridge".to_owned()),
        labels: Some(labels([("zirbana.project", PROJECT)])),
        ..Network::default()
    }
}

fn relabelled(held: ContainerInspectResponse, key: &str, value: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.into_iter().flatten().chain([(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

const fn restarting(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

// --- [BODIES]

#[rstest]
#[case::linux(Os::Linux, Some(vec!["host.docker.internal:172.17.0.1".to_owned()]))]
#[case::mac(Os::Macos, None)]
fn a_bare_container_starts_with_a_project_address_and_a_host_route(#[case] system: Os, #[case] extra_hosts: Option<Vec<String>>) -> Result<(), Failure> {
    let requested = search("", system)?;
    let body = requested.body;
    let host = body.host_config.unwrap_or_default();
    let aliases = body.networking_config.and_then(|network| network.endpoints_config).and_then(|mut endpoints| endpoints.remove("zirbana.tools.local")).and_then(|endpoint| endpoint.aliases);
    assert_eq!((requested.name.as_str(), requested.started, requested.image.reference.as_str(), body.stop_timeout), (SEARCH, true, IMAGE, Some(10)));
    assert_eq!((host.network_mode.as_deref(), aliases, host.extra_hosts), (Some("zirbana.tools.local"), Some(vec!["search".to_owned()]), extra_hosts));
    assert_eq!(host.restart_policy, Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)));
    Ok(())
}

#[rstest]
#[case::manual_and_never_stopped_by_int(r#","keep":{"start":"manual","restart":"never","stop":{"signal":"INT","within":"1s 1us"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), 2, Some("SIGINT"))]
#[case::three_starts(r#","keep":{"start":"manual","restart":"on-failure","attempts":3,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 2)), 1, None)]
#[case::one_start(r#","keep":{"start":"manual","restart":"on-failure","attempts":1,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), 1, None)]
fn supervision_reaches_docker_as_its_restart_policy_start_and_stop(
    #[case] fields: &str,
    #[case] policy: Option<RestartPolicy>,
    #[case] stop_timeout: i64,
    #[case] stop_signal: Option<&str>,
) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    let host = wanted.body.host_config.unwrap_or_default();
    let got = (host.restart_policy, host.auto_remove, wanted.started, wanted.body.stop_timeout, wanted.body.stop_signal);
    assert_eq!(got, (policy, None, false, Some(stop_timeout), stop_signal.map(str::to_owned)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::created(EXPIRING, None, &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_its_label(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[], Some("2026-11-25T08:00:00Z"))]
#[case::file_is_authoritative_even_when_label_is_later(
    EXPIRING,
    Some((SEARCH, "2026-11-28T08:00:00Z")),
    &[(SEARCH, "2026-11-27T08:00:00Z")],
    Some("2026-11-27T08:00:00Z")
)]
#[case::file_of_another_container(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[("zirbana.tools.local.other", "2026-11-27T08:00:00Z")], Some("2026-11-25T08:00:00Z"))]
#[case::label_no_instant(EXPIRING, Some((SEARCH, "soon")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_another_name(EXPIRING, Some(("zirbana.tools.local.other", "2026-11-25T08:00:00Z")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::stable("", Some((SEARCH, "2026-11-25T08:00:00Z")), &[(SEARCH, "2026-11-27T08:00:00Z")], None)]
fn expiring_container_takes_the_deadline_in_force_of_the_one_it_replaces_and_no_other_takes_one(
    #[case] fields: &str,
    #[case] labelled: Option<(&str, &str)>,
    #[case] filed: &[(&str, &str)],
    #[case] want: Option<&str>,
) -> Result<(), Failure> {
    let held = labelled.map(|(name, deadline)| ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.deadline", deadline)])), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    });
    let deadlines = filed.iter().map(|(name, deadline)| Ok((format!("id-{name}"), Deadline { at: deadline.parse()?, accepted: 0, .. }))).collect::<Result<BTreeMap<_, _>, Failure>>()?;
    let spec = spec_of(&row("search", fields, Os::Linux)?, Os::Linux, held.as_slice(), &deadlines)?;
    let labels = spec.labels()?;
    assert_eq!(labels.get("zirbana.deadline").map(String::as_str), want, "fields {fields}, held {labelled:?}, files {filed:?}, at {NOW}");
    Ok(())
}

#[test]
fn only_the_same_expiry_policy_and_project_carry_a_prior_deadline_across_replacement() -> Result<(), Failure> {
    let earlier = search(EXPIRING, Os::Linux)?;
    let held = relabelled(holding(&earlier)?, "zirbana.deadline", "2026-11-25T08:00:00Z");
    let wrong_owner = relabelled(held.clone(), "zirbana.project", "another.local");
    let replacement = r#","lifetime":{"expiring":{"time":"2d"}},"command":["sleep","300"]"#;
    let changed_policy = r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#;
    let attempts = [(replacement, held.clone(), "2026-11-25T08:00:00Z"), (changed_policy, held, "2026-11-26T10:00:00Z"), (replacement, wrong_owner, "2026-11-26T10:00:00Z")];
    let (measured, expected): (Vec<_>, Vec<_>) = attempts
        .into_iter()
        .map(|(fields, prior, expected)| {
            let candidate = spec_of(&row("search", fields, Os::Linux)?, Os::Linux, &[prior], &BTreeMap::new())?;
            Ok::<_, Failure>((candidate.labels()?.remove("zirbana.deadline"), Some(expected.to_owned())))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip();
    assert_eq!(measured, expected);
    Ok(())
}
