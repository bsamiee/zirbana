use core::{cell::RefCell, error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, EndpointSettings, Health, HealthStatusEnum, HostConfig, NetworkingConfig, PortBinding};
use nonempty_collections::NEVec;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use serde_json::json;
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::projects::plan::{Change, Plan, Resource, Run};
use zirbana_docker::{ContainerSpec, Label, Namespace, Project};
use zirbana_docker::{containers::comparison::Difference, containers::health::Probe, projects::Observation};
use zirbana_registry::PinnedImage;

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Service {
    port: Option<u16>,
    revision: u8,
}

fn services() -> impl Strategy<Value = BTreeMap<&'static str, Service>> {
    btree_map(select(&["api", "cache", "web"]), (option::weighted(0.8, 8001_u16..8003), 0_u8..2), 0..4).prop_map(|drawn| {
        let mut taken = BTreeSet::new();
        drawn.into_iter().map(|(name, (port, revision))| (name, Service { port: port.filter(|fixed| taken.insert(*fixed)), revision })).collect()
    })
}

fn project() -> Project { Project::new(Namespace::new("plan"), "shop") }

fn spec(name: &str, Service { port, revision }: Service) -> io::Result<ContainerSpec> {
    let project = project();
    let binding = |fixed: u16| HashMap::from([("80/tcp".to_owned(), Some(vec![PortBinding { host_ip: None, host_port: Some(fixed.to_string()) }]))]);
    let host_config = Some(HostConfig { port_bindings: port.map(binding), ..HostConfig::default() });
    let networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project.network().name, EndpointSettings::default())])) });
    let body = ContainerCreateBody { env: Some(vec![format!("REVISION={revision}")]), host_config, networking_config, ..ContainerCreateBody::default() };
    Ok(ContainerSpec { identity: name.to_owned(), name: project.container_name(name), project, image: PinnedImage::parse(IMAGE).map_err(io::Error::other)?, body, .. })
}

fn running(spec: &ContainerSpec) -> io::Result<ContainerInspectResponse> {
    let ports = spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
    let health = json!({ "StartPeriod": 60_000_000_000_u64, "StartInterval": 250_000_000 });
    let report = json!({
        "Id": spec.identity, "Name": spec.name, "Image": spec.image.digest, "State": { "Running": true, "Status": "running" }, "Mounts": [],
        "Config": { "Labels": spec.labels().map_err(io::Error::other)?, "Env": spec.body.env, "Healthcheck": health },
        "HostConfig": spec.body.host_config, "NetworkSettings": { "Ports": ports, "Networks": { (spec.project.network().name): { "NetworkID": "network" } } },
    });
    serde_path_to_error::deserialize(report).map_err(io::Error::other)
}

fn observed(specs: &[ContainerSpec]) -> io::Result<Observation> {
    let project = project();
    let namespace = &project.namespace;
    let separate = [Label::Manager, Label::Session].map(|label| {
        let labels = HashMap::from([(namespace.key(Label::Project), project.name.as_str()), (namespace.key(label), "other")]);
        serde_path_to_error::deserialize(json!({ "Id": namespace.key(label), "Name": namespace.key(label), "Config": { "Labels": labels } })).map_err(io::Error::other)
    });
    let containers = specs.iter().map(running).chain(separate).collect::<io::Result<_>>()?;
    let network = project.network();
    let network = json!({ "Id": "network", "Name": network.name, "Labels": network.labels, "Driver": network.driver, "Options": network.options });
    let networks = (!specs.is_empty()).then(|| serde_path_to_error::deserialize(network).map_err(io::Error::other)).transpose()?.into_iter().collect();
    Ok(Observation { containers, networks, ..Observation::default() })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_plan_converges_without_sharing_fixed_host_ports(
    #[strategy = services()] before: BTreeMap<&'static str, Service>,
    #[strategy = services()] after: BTreeMap<&'static str, Service>,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let specs = |services: &BTreeMap<&str, Service>| services.iter().map(|(name, &service)| spec(name, service)).collect::<io::Result<Vec<_>>>();
    let wanted = specs(&after)?;
    let plan = Plan::new(&project(), &wanted, &[], &observed(&specs(&before)?)?)?;
    let (held, broken, turn) = (RefCell::new(before), RefCell::new(Vec::new()), RefCell::new(pauses.into_iter()));
    let apply = async |change: Change| {
        let pause = turn.borrow_mut().next().unwrap_or_default();
        for _ in 0..pause {
            yield_now().await;
        }
        let resources = change.resources();
        match change {
            Change::Remove { resource: Resource::Container(_), id } =>
                if held.borrow_mut().remove(id.as_str()).is_none() {
                    broken.borrow_mut().push(format!("removes {id}"));
                },
            Change::Install(members) => {
                let names = members.iter().map(|member| member.spec.identity.as_str()).collect::<Vec<_>>();
                let arriving = after.iter().filter(|(name, _)| names.contains(name));
                let mut beside = held.borrow_mut();
                beside.retain(|name, _| !names.contains(name));
                let is_taken = |port: u16| beside.values().any(|other| other.port == Some(port));
                broken.borrow_mut().extend(arriving.clone().filter(|(_, service)| service.port.is_some_and(is_taken)).map(|(name, _)| format!("{name} starts beside {beside:?}")));
                beside.extend(arriving);
            }
            _ => (),
        }
        Ok::<_, NEVec<io::Error>>(vec![String::new(); resources.len().get()])
    };
    let progress = Builder::new_current_thread().build()?.block_on(plan.execute(const { NonZero::new(4).unwrap() }, apply));
    prop_assert_eq!((held.into_inner(), broken.into_inner(), progress.withheld), (after, Vec::new(), BTreeMap::new()));
    let again = Plan::new(&project(), &wanted, &[], &observed(&wanted)?)?;
    let changed = again.steps.iter().filter(|step| !matches!(step.change, Change::Keep { update: None, run: None, .. })).collect::<Vec<_>>();
    prop_assert_eq!(changed, Vec::<&_>::new(), "a second plan");
}

#[rstest]
#[case::dead(|held: &mut ContainerInspectResponse| held.state.get_or_insert_default().status = Some(ContainerStateStatusEnum::DEAD), Difference::Dead)]
#[case::recreated_network(
    |held: &mut ContainerInspectResponse| {
        let networks = held.network_settings.iter_mut().flat_map(|settings| settings.networks.iter_mut().flat_map(HashMap::values_mut));
        networks.for_each(|endpoint| endpoint.network_id = Some("previous".to_owned()));
    },
    Difference::NETWORKS
)]
#[case::removed_memory_limit(|held: &mut ContainerInspectResponse| held.host_config.get_or_insert_default().memory = Some(67_108_864), Difference::Field("HostConfig.Memory".into()))]
fn a_change_that_requires_replacement_names_the_reason(#[case] edit: fn(&mut ContainerInspectResponse), #[case] reason: Difference) -> Result<(), Box<dyn Error>> {
    let wanted = [spec("web", Service::default())?];
    let mut held = observed(&wanted)?;
    edit(held.containers.first_mut().ok_or("missing web container")?);
    let changes = Plan::new(&project(), &wanted, &[], &held)?.steps.into_iter().map(|step| step.change);
    let reasons = changes.filter_map(|change| if let Change::Install(members) = change { Some(members.first().reasons.clone()) } else { None }).collect::<Vec<_>>();
    assert_eq!(reasons, [[reason]]);
    Ok(())
}

#[rstest]
#[case::unknown(None, false, Some(Run::Probe))]
#[case::recorded(None, true, None)]
#[case::healthy(Some(HealthStatusEnum::HEALTHY), false, None)]
#[case::unhealthy(Some(HealthStatusEnum::UNHEALTHY), true, Some(Run::Probe))]
fn health_and_recorded_readiness_decide_the_port_probe(#[case] status: Option<HealthStatusEnum>, #[case] is_recorded: bool, #[case] want: Option<Run>) -> Result<(), Box<dyn Error>> {
    let wanted = [ContainerSpec { probe: Probe { port: NonZero::new(80), .. }, ..spec("web", Service::default())? }];
    let mut held = observed(&wanted)?;
    let container = held.containers.first_mut().ok_or("missing web container")?;
    container.state.get_or_insert_default().health = Some(Health { status, ..Health::default() });
    held.ready.extend(is_recorded.then(|| "web".to_owned()));
    let changes = Plan::new(&project(), &wanted, &[], &held)?.steps.into_iter().map(|step| step.change);
    let runs = changes.filter_map(|change| if let Change::Keep { run, .. } = change { Some(run) } else { None }).collect::<Vec<_>>();
    assert_eq!(runs, [want]);
    Ok(())
}
