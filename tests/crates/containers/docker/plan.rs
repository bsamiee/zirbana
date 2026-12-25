use core::cell::RefCell;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, EndpointSettings, HealthConfig, HostConfig, MountPoint, Network, NetworkSettings,
    NetworkingConfig, PortBinding,
};
use nonempty_collections::NEVec;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use tokio::runtime::Builder;
use tokio::task::yield_now;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Resource};
use zirbana_docker::{ContainerSpec, Label, Namespace, Project};
use zirbana_registry::PinnedImage;

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Service {
    port: Option<u16>,
    folder: Option<&'static str>,
    revision: u8,
}

impl Service {
    fn excludes(&self, other: &Self) -> bool { self.port.is_some() && self.port == other.port || self.folder.is_some() && self.folder == other.folder }
}

type Services = BTreeMap<&'static str, Service>;

fn services() -> impl Strategy<Value = Services> {
    let drawing = (option::of(8001_u16..8004), option::of(select(&["/srv/a", "/srv/b"])), 0_u8..2).prop_map(|(port, folder, revision)| Service { port, folder, revision });
    btree_map(select(&["api", "cache", "search", "web"]), drawing, 0..5).prop_map(|drawn| {
        let mut taken = BTreeSet::new();
        drawn.into_iter().map(|(name, service)| (name, Service { port: service.port.filter(|port| taken.insert(*port)), ..service })).collect()
    })
}

fn project() -> Project { Project::new(Namespace::new("plan"), "shop") }

fn spec(name: &str, Service { port, folder, revision }: &Service) -> io::Result<ContainerSpec> {
    let project = project();
    let binding = |fixed: &u16| HashMap::from([("80/tcp".to_owned(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(fixed.to_string()) }]))]);
    let body = ContainerCreateBody {
        env: Some(vec![format!("REVISION={revision}")]),
        host_config: Some(HostConfig { port_bindings: port.as_ref().map(binding), binds: folder.map(|folder| vec![format!("{folder}:/data")]), ..HostConfig::default() }),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project.network().name, EndpointSettings::default())])) }),
        ..ContainerCreateBody::default()
    };
    Ok(ContainerSpec { identity: name.to_owned(), name: project.container_name(name), project, image: PinnedImage::parse(IMAGE).map_err(io::Error::other)?, body, .. })
}

fn running(name: &str, service: &Service) -> io::Result<ContainerInspectResponse> {
    let spec = spec(name, service)?;
    let health = HealthConfig { start_period: Some(60_000_000_000), start_interval: Some(250_000_000), ..HealthConfig::default() };
    let endpoint = EndpointSettings { network_id: Some("network".to_owned()), ..EndpointSettings::default() };
    let mount = |folder: &str| MountPoint { typ: Some("bind".to_owned()), source: Some(folder.to_owned()), destination: Some("/data".to_owned()), rw: Some(true), ..MountPoint::default() };
    Ok(ContainerInspectResponse {
        id: Some(name.to_owned()),
        name: Some(format!("/{}", spec.name)),
        image: Some(spec.image.digest.to_string()),
        config: Some(ContainerConfig { labels: Some(spec.labels().map_err(io::Error::other)?), env: spec.body.env, healthcheck: Some(health), ..ContainerConfig::default() }),
        network_settings: Some(NetworkSettings {
            networks: Some(HashMap::from([(spec.project.network().name, endpoint)])),
            ports: spec.body.host_config.as_ref().and_then(|host| host.port_bindings.clone()),
            ..NetworkSettings::default()
        }),
        host_config: spec.body.host_config,
        state: Some(ContainerState { running: Some(true), status: Some(ContainerStateStatusEnum::RUNNING), ..ContainerState::default() }),
        mounts: Some(service.folder.into_iter().map(mount).collect()),
        ..ContainerInspectResponse::default()
    })
}

fn observed(services: &Services) -> io::Result<Observation> {
    let (namespace, network) = (project().namespace, project().network());
    let separate = [("supervised", Label::Manager), ("session", Label::Session)].map(|(name, label)| {
        let labels = [(namespace.key(Label::Project), "shop".to_owned()), (namespace.key(label), name.to_owned())].into();
        ContainerInspectResponse {
            id: Some(name.to_owned()),
            name: Some(format!("/{name}")),
            config: Some(ContainerConfig { labels: Some(labels), ..ContainerConfig::default() }),
            ..ContainerInspectResponse::default()
        }
    });
    Ok(Observation {
        containers: services.iter().map(|(name, service)| running(name, service)).chain(separate.map(Ok)).collect::<io::Result<_>>()?,
        networks: Vec::from_iter((!services.is_empty()).then(|| Network {
            name: Some(network.name),
            id: Some("network".to_owned()),
            labels: network.labels,
            driver: network.driver,
            options: network.options,
            ..Network::default()
        })),
        network_members: BTreeMap::from([("network".to_owned(), services.keys().map(|&name| name.to_owned()).collect())]),
        ..Observation::default()
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_plan_reaches_the_declared_services_and_starts_none_beside_one_that_leaves_with_its_port_or_folder(
    #[strategy = services()] before: Services,
    #[strategy = services()] after: Services,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let wanted = after.iter().map(|(name, service)| spec(name, service)).collect::<io::Result<Vec<_>>>()?;
    let (held, broken, turn) = (RefCell::new(before.clone()), RefCell::new(Vec::new()), RefCell::new(pauses.iter()));
    let named = |id: &str| before.keys().chain(after.keys()).copied().find(|name| *name == id);
    let apply = async |change: Change| {
        let pause = turn.borrow_mut().next().copied().unwrap_or_default();
        for _ in 0..pause {
            yield_now().await;
        }
        let resources = change.resources();
        match change {
            Change::Remove { resource: Resource::Container(_), id } => match named(&id).and_then(|name| held.borrow_mut().remove(name)) {
                Some(_) => (),
                None => broken.borrow_mut().push(format!("removes {id}")),
            },
            Change::Install(members) => {
                let names = members.iter().filter_map(|member| named(&member.spec.identity)).collect::<Vec<_>>();
                let arriving = names.iter().filter_map(|name| Some((*name, after.get(name)?.clone()))).collect::<Services>();
                let leaving =
                    held.borrow().iter().filter(|(name, service)| !names.contains(name) && after.get(*name) != Some(*service)).map(|(name, service)| (*name, service.clone())).collect::<Services>();
                broken.borrow_mut().extend(arriving.iter().filter(|(_, one)| leaving.values().any(|other| one.excludes(other))).map(|(name, _)| format!("{name} starts beside {leaving:?}")));
                held.borrow_mut().extend(arriving);
            }
            _ => (),
        }
        Ok::<_, NEVec<io::Error>>(resources.into_iter().map(|resource| (resource, String::new())).collect())
    };
    let plan = Plan::new(&project(), &wanted, &[], &observed(&before)?)?;
    let progress = Builder::new_current_thread().build()?.block_on(plan.execute(const { NonZero::new(4).unwrap() }, apply));
    prop_assert_eq!((held.into_inner(), broken.into_inner(), progress.withheld), (after.clone(), Vec::new(), Vec::new()));
    let again = Plan::new(&project(), &wanted, &[], &observed(&after)?)?;
    let changed = again.steps.iter().filter(|step| !matches!(step.change, Change::Keep { update: None, run: None, .. })).collect::<Vec<_>>();
    prop_assert_eq!(changed, Vec::<&_>::new(), "a second plan");
}

#[rstest]
#[case::docker_could_not_remove_it(|held: &mut ContainerInspectResponse| held.state.get_or_insert_default().status = Some(ContainerStateStatusEnum::DEAD), Difference::Dead)]
#[case::its_network_was_made_again(
    |held: &mut ContainerInspectResponse| {
        let networks = held.network_settings.iter_mut().flat_map(|settings| settings.networks.iter_mut().flat_map(HashMap::values_mut));
        networks.for_each(|endpoint| endpoint.network_id = Some("previous".to_owned()));
    },
    Difference::NETWORKS
)]
#[case::it_has_a_limit_nobody_states(|held: &mut ContainerInspectResponse| held.host_config.get_or_insert_default().memory = Some(67_108_864), Difference::Field("HostConfig".into()))]
fn a_container_that_no_update_can_repair_is_replaced(#[case] edit: fn(&mut ContainerInspectResponse), #[case] reason: Difference) -> Result<(), Box<dyn core::error::Error>> {
    let services = Services::from([("web", Service { port: None, folder: None, revision: 0 })]);
    let mut held = observed(&services)?;
    held.containers.iter_mut().filter(|held| held.id.as_deref() == Some("web")).for_each(edit);
    let wanted = services.iter().map(|(name, service)| spec(name, service)).collect::<io::Result<Vec<_>>>()?;
    let changes = Plan::new(&project(), &wanted, &[], &held)?.steps.into_iter().map(|step| step.change);
    let reasons = changes.filter_map(|change| if let Change::Install(members) = change { Some(members.first().reasons.clone()) } else { None }).collect::<Vec<_>>();
    assert_eq!(reasons, [[reason]]);
    Ok(())
}
