use core::{assert_matches, cell::RefCell, error::Error, iter, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerSummaryNetworkSettings, DeviceMapping, DeviceRequest,
    EndpointIpamConfig, EndpointSettings, Health, HealthStatusEnum, HostConfig, Mount, MountBindOptions, MountPoint, MountType, MountVolumeOptions, Network, NetworkCreateRequest, NetworkSettings,
    NetworkingConfig, PortBinding, Volume,
};
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, btree_set, vec};
use proptest::prelude::{Strategy, any, prop_assert, prop_assert_eq};
use proptest::sample::{Index, select};
use proptest::{bool::weighted, option, property_test};
use rstest::rstest;
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::health::Probe;
use zirbana_docker::containers::{Container, Exit, Provenance, Revision, State, succession::Order, temporary::IMAGES};
use zirbana_docker::networks::{self, Membership};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Adjustment, Applied, Change, Desired, Interruption, Plan, Step};
use zirbana_docker::volumes::directory;
use zirbana_docker::{ConflictReason, ContainerSpec, DockerError, Label, Namespace, Owner, Project, Resource, SharedNetwork};
use zirbana_registry::sha256;

// --- [VALUES] --------------------------------------------------------------------------

const FAILED: Exit = Exit { status: 1, cause: None };
const PORT: NonZero<u16> = NonZero::new(80).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Service {
    port: Option<u16> = None,
    volume: Option<&'static str> = None,
    revision: u8 = 0,
    is_shared: bool = false,
}

impl Service {
    fn excludes(&self, other: &Self) -> bool { self.port.is_some() && self.port == other.port || self.volume.is_some() && self.volume == other.volume }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn planned(desired: &Desired, observed: &Observation) -> Result<Plan, DockerError> { Plan::new(&project(), desired, observed) }
fn on_web(desired: &Desired, observed: &Observation) -> Result<Step, Box<dyn Error>> { Ok(planned(desired, observed)?.step(&named("web")).cloned().ok_or("web is not planned")?) }
fn service(resource: &Resource) -> Option<&str> { if let Resource::Container(name) = resource { name.rsplit('.').next() } else { None } }
fn differences(step: &Step) -> Vec<&Difference> { step.members().iter().flat_map(|member| &member.reasons).collect() }

fn refused(planned: Result<Plan, DockerError>) -> Result<BTreeMap<String, ConflictReason>, DockerError> {
    match planned {
        Err(DockerError::Conflict(conflicts)) => Ok(conflicts.into_iter().map(|conflict| (conflict.resource.name().to_owned(), conflict.reason)).collect()),
        planned => planned.map(|_| BTreeMap::new()),
    }
}

fn performed(parts: Vec<Plan>, before: BTreeMap<&'static str, Service>, after: &BTreeMap<&'static str, Service>, pauses: Vec<u8>) -> io::Result<(BTreeMap<&'static str, Service>, Vec<String>)> {
    let (held, broken, turn) = (RefCell::new(before), RefCell::new(Vec::new()), RefCell::new(pauses.into_iter()));
    let apply = async |step: Step| {
        let pause = turn.borrow_mut().next().unwrap_or_default();
        for _ in 0..pause {
            yield_now().await;
        }
        let named = |is_concerned| step.resources.iter().filter(|_| is_concerned).filter_map(service).collect::<BTreeSet<_>>();
        let [leaving, arriving] = [step.is_removal(), matches!(step.change, Change::Install(_))].map(named);
        let mut beside = held.borrow_mut();
        beside.retain(|name, _| !leaving.contains(name) && !arriving.contains(name));
        let arriving = after.iter().filter(|(name, _)| arriving.contains(*name));
        let is_early = |service: &Service| beside.values().any(|other| service.excludes(other));
        broken.borrow_mut().extend(arriving.clone().filter(|(_, service)| is_early(service)).map(|(name, _)| format!("{name} starts beside {beside:?}")));
        beside.extend(arriving);
        Ok::<_, NEVec<io::Error>>(vec![String::new(); step.resources.len().get()])
    };
    let performing = join_all(parts.into_iter().map(|part| part.execute(const { NonZero::new(4).unwrap() }, &apply)));
    let applied = Builder::new_current_thread().build()?.block_on(performing);
    let withheld = applied.into_iter().flat_map(|applied| applied.withheld.into_keys()).map(|resource| format!("{resource} was left as it was"));
    Ok((held.into_inner(), broken.into_inner().into_iter().chain(withheld).collect()))
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DECLARATIONS]

fn services() -> impl Strategy<Value = BTreeMap<&'static str, Service>> {
    let settings = (option::weighted(0.8, 8001_u16..8003), option::weighted(0.6, select(&["orders", "pages"])), 0_u8..2);
    btree_map(select(&["api", "cache", "web"]), settings, 0..4).prop_map(|drawn| {
        let (mut ports, mut volumes) = (BTreeSet::new(), BTreeSet::new());
        let services = drawn.into_iter().map(|(name, (port, volume, revision))| {
            let (port, volume) = (port.filter(|fixed| ports.insert(*fixed)), volume.filter(|named| volumes.insert(*named)));
            (name, Service { port, volume, revision, .. })
        });
        services.collect()
    })
}

fn project() -> Project { Project::new(Namespace::new("plan"), "shop") }
fn session(engine: &str) -> Owner { Owner { home: "home".to_owned(), session: "shop".to_owned(), engine: engine.to_owned() } }
fn shared() -> SharedNetwork { SharedNetwork { owner: project().name, peer: "reports".to_owned() } }
fn web(service: Service) -> ContainerSpec { spec("web", service) }
fn specs(services: &BTreeMap<&'static str, Service>) -> Vec<ContainerSpec> { services.iter().map(|(name, &service)| spec(name, service)).collect() }

fn spec(name: &str, Service { port, volume, revision, is_shared }: Service) -> ContainerSpec {
    let project = project();
    let host = volume.map_or_else(HostConfig::default, |named| mounting(mount(MountType::VOLUME, &project.container_name(named))));
    let body = ContainerCreateBody { env: Some(vec![format!("REVISION={revision}")]), host_config: Some(host), ..ContainerCreateBody::default() };
    let ports = port.map(|fixed| (PORT, NonZero::new(fixed)));
    let spec = ContainerSpec { probe: Probe { .. }, ..ContainerSpec::service(&project, name, IMAGES.curl.clone(), ports.as_slice(), body) };
    spec.sharing(&project, is_shared.then(shared))
}

fn on(host: HostConfig) -> ContainerSpec {
    let mut web = web(Service { .. });
    web.body.host_config = Some(host);
    web
}

fn mount(typ: MountType, source: &str) -> Mount { Mount { typ: Some(typ), source: Some(source.to_owned()), target: Some("/data".to_owned()), ..Mount::default() } }
fn mounting(mount: Mount) -> HostConfig { HostConfig { mounts: Some(vec![mount]), ..HostConfig::default() } }

fn reading(folder: &str, writes_below: bool) -> ContainerSpec {
    let bind_options = Some(MountBindOptions { read_only_non_recursive: Some(writes_below), ..MountBindOptions::default() });
    on(mounting(Mount { read_only: Some(true), bind_options, ..mount(MountType::BIND, folder) }))
}

fn storing_in(folder: &str) -> ContainerSpec {
    let volume_options = Some(MountVolumeOptions { subpath: Some(folder.to_owned()), ..MountVolumeOptions::default() });
    on(mounting(Mount { volume_options, ..mount(MountType::VOLUME, "orders") }))
}

fn joined(mut spec: ContainerSpec, endpoint: EndpointSettings) -> ContainerSpec {
    spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project().network().name, endpoint)])) });
    spec
}

fn reserving(host: u8) -> EndpointSettings {
    let addresses = EndpointIpamConfig { ipv4_address: Some(format!("172.30.0.{host}")), ..EndpointIpamConfig::default() };
    EndpointSettings { ipam_config: Some(addresses), ..EndpointSettings::default() }
}

fn provenance(revision: &str) -> Provenance { Provenance { labels: [("revision".to_owned(), revision.to_owned())].into(), variables: [("REVISION".to_owned(), revision.to_owned())].into() } }
fn upload(path: &str, content: &str, on_change: UploadChange) -> Upload { Upload { path: path.to_owned(), bytes: content.as_bytes().to_vec().into(), on_change, .. } }
fn files(read: &str, updated_by_its_owner: &str) -> Vec<Upload> { vec![upload("/etc/read", read, UploadChange::Recreate), upload("/etc/updated", updated_by_its_owner, UploadChange::Keep)] }
fn converging(specs: impl IntoIterator<Item = ContainerSpec>) -> Desired { Desired { containers: specs.into_iter().map(NEVec::new).collect(), .. } }
fn named(name: &str) -> Resource { Resource::Container(project().container_name(name)) }

// --- [OBSERVATIONS]

fn observed(specs: &[ContainerSpec]) -> Result<Observation, DockerError> {
    let project = project();
    let separate = [Label::Manager, Label::Session].map(|label| {
        let labels = [(project.namespace.key(Label::Project), project.name.clone()), (project.namespace.key(label), "other".to_owned())].into();
        let config = ContainerConfig { labels: Some(labels), ..ContainerConfig::default() };
        inspected(label.into(), "separate", ContainerInspectResponse { config: Some(config), ..ContainerInspectResponse::default() })
    });
    let containers = specs.iter().map(running).chain(separate).collect::<Result<_, _>>()?;
    let networks = specs.first().map(|_| network("network", project.network())).transpose()?.into_iter().collect();
    Ok(Observation { project, containers, networks, .. })
}

fn holding(spec: &ContainerSpec, edit: impl FnOnce(&mut Container)) -> Result<Observation, DockerError> {
    let mut held = observed(slice::from_ref(spec))?;
    _ = held.containers.first_mut().map(edit);
    Ok(held)
}

fn inspected(id: &str, name: &str, inspection: ContainerInspectResponse) -> Result<Container, DockerError> {
    let state = ContainerState { status: Some(ContainerStateStatusEnum::RUNNING), ..ContainerState::default() };
    ContainerInspectResponse { id: Some(id.to_owned()), name: Some(name.to_owned()), state: Some(state), ..inspection }.try_into()
}

fn running(spec: &ContainerSpec) -> Result<Container, DockerError> {
    let host = spec.body.host_config.clone().unwrap_or_default();
    let mounted = |mount: &Mount| {
        let volume = mount.source.clone().filter(|_| mount.typ == Some(MountType::VOLUME));
        let source = volume.as_ref().map(|volume| format!("/var/lib/docker/volumes/{volume}/_data")).or_else(|| mount.source.clone());
        MountPoint { typ: mount.typ.map(|typ| typ.to_string()), name: volume, source, destination: mount.target.clone(), rw: Some(mount.read_only != Some(true)), ..MountPoint::default() }
    };
    let mounts = host.mounts.iter().flatten().map(mounted).collect();
    let endpoints = spec.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten());
    let networks = endpoints.map(|(name, endpoint)| (name.clone(), EndpointSettings { network_id: Some("network".to_owned()), ip_address: Some("172.30.0.9".to_owned()), ..endpoint.clone() }));
    let networks = NetworkSettings { ports: host.port_bindings.clone(), networks: Some(networks.collect()), ..NetworkSettings::default() };
    let config = ContainerConfig { labels: Some(spec.labels(&project())?), ..ContainerConfig::default() };
    let inspection = ContainerInspectResponse { config: Some(config), host_config: Some(host), mounts: Some(mounts), network_settings: Some(networks), ..ContainerInspectResponse::default() };
    inspected(&spec.identity, &spec.name, inspection)
}

fn network(id: &str, request: NetworkCreateRequest) -> Result<Network, DockerError> {
    Ok(Network { id: Some(id.to_owned()), labels: Some(networks::labels(&project().namespace, &request)?), name: Some(request.name), ..Network::default() })
}

fn volume(owner: &Project, folder: &str) -> Result<Volume, DockerError> {
    let name = project().container_name("orders");
    let request = owner.volume(name.clone(), "web", Some(directory(Path::new(folder))?));
    Ok(Volume { name, driver: request.driver.unwrap_or_default(), labels: request.labels.unwrap_or_default(), options: request.driver_opts.unwrap_or_default(), ..Volume::default() })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDER]

#[property_test]
fn a_plan_converges_whole_or_in_parts_and_no_two_containers_hold_a_port_or_a_volume_at_once(
    #[strategy = services()] before: BTreeMap<&'static str, Service>,
    #[strategy = services()] after: BTreeMap<&'static str, Service>,
    #[strategy = any::<bool>()] is_whole: bool,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let wanted = specs(&after);
    let plan = planned(&converging(wanted.clone()), &observed(&specs(&before))?)?;
    let (steps, waits) = (plan.steps.iter().filter(|step| !step.is_provision()).count(), plan.steps.iter().flat_map(|step| &step.needs).filter_map(service).count());
    let parts = if is_whole { vec![plan] } else { plan.separate() };
    prop_assert!(is_whole || waits > 0 || parts.len() == steps, "steps that wait for no container are in one part: {parts:?}");
    prop_assert_eq!(performed(parts, before, &after, pauses)?, (after, Vec::new()));
    let again = planned(&converging(wanted.clone()), &observed(&wanted)?)?;
    prop_assert_eq!(again.steps.iter().filter(|step| !step.is_unchanged()).collect::<Vec<_>>(), Vec::<&Step>::new(), "a second plan");
}

#[property_test]
fn a_selection_changes_its_containers_alone_and_is_refused_while_another_one_holds_what_they_take(
    #[strategy = services()] before: BTreeMap<&'static str, Service>,
    #[strategy = services()] after: BTreeMap<&'static str, Service>,
    #[strategy = btree_set(select(&["api", "cache", "web"]), 0..4)] chosen: BTreeSet<&'static str>,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let [staying, taken] =
        [(&before, false), (&after, true)].map(|(services, is_chosen)| services.clone().into_iter().filter(|(name, _)| chosen.contains(name) == is_chosen).collect::<BTreeMap<_, _>>());
    let is_blocked = taken.values().any(|next| staying.values().any(|held| next.excludes(held)));
    let plan = planned(&converging(specs(&after)), &observed(&specs(&before))?)?;
    match plan.select(|name| name.rsplit('.').next().is_some_and(|service| chosen.contains(service))) {
        Err(DockerError::Conflict(conflicts)) => prop_assert!(is_blocked && conflicts.iter().all(|conflict| matches!(conflict.reason, ConflictReason::Unselected(_))), "{conflicts:?}"),
        part => {
            let (mut held, broken) = performed(vec![part?], before, &after, pauses)?;
            held.retain(|name, _| !chosen.contains(name) || after.contains_key(name));
            prop_assert_eq!((is_blocked, held, broken), (false, staying.into_iter().chain(taken).collect(), Vec::new()));
        }
    }
}

#[rstest]
#[case::it_waits_for_a_new_one(Service { .. }, _, &[("web", false)], &[])]
#[case::a_new_one_takes_its_port(Service { port: Some(8001), .. }, _, &[("old", true), ("web", false)], &[])]
#[case::one_beside_it_is_replaced(Service { .. }, Service { .. }, &[("web", false)], &[("old", true)])]
fn a_split_plan_has_apart_a_removal_that_waits_for_no_change_and_that_no_change_waits_for(
    #[case] old: Service,
    #[case(opt)] former: Option<Service>,
    #[case] changes: &[(&str, bool)],
    #[case] removals: &[(&str, bool)],
) -> Result<(), Box<dyn Error>> {
    let held = [Some(spec("old", old)), former.map(web)].into_iter().flatten().collect::<Vec<_>>();
    let (changing, removing) = planned(&converging([web(Service { port: Some(8001), revision: 1, .. })]), &observed(&held)?)?.split_removals();
    let parts = [&changing, &removing].map(|part| part.steps.iter().filter_map(|step| Some((service(step.resources.first())?, step.is_removal()))).collect::<BTreeSet<_>>());
    assert_eq!(parts, [changes, removals].map(|steps| steps.iter().copied().collect::<BTreeSet<_>>()), "{changing:?} and {removing:?}");
    Ok(())
}

#[property_test]
fn a_step_runs_once_after_all_it_needs_and_a_failure_withholds_its_dependents_alone(
    #[strategy = vec((vec(any::<Index>(), 0..4), weighted(0.25), 0_usize..4), 4..12)] drawn: Vec<(Vec<Index>, bool, usize)>,
    #[strategy = (1_usize..5).prop_filter_map("positive concurrency", NonZero::new)] bound: NonZero<usize>,
) {
    let named = |position: usize| Resource::Container(position.to_string());
    let needed = |position: usize, needs: &[Index]| needs.iter().filter(|_| position > 0).map(|need| named(need.index(position))).collect::<BTreeSet<_>>();
    let steps = drawn.iter().enumerate().rev().map(|(position, (needs, ..))| {
        let change = Change::RemoveNetwork { name: position.to_string(), id: String::new() };
        Step { resources: nev![named(position)], change, needs: needed(position, needs), .. }
    });
    let (running, ended) = (RefCell::new(BTreeSet::new()), RefCell::new(BTreeSet::new()));
    let applying = Plan { steps: steps.collect() }.execute(bound, async |step: Step| {
        let resource = step.resources.first().clone();
        let planned = resource.name().parse::<usize>().ok().and_then(|position| Some((position, drawn.get(position)?)));
        let (position, (needs, fails, pauses)) = planned.ok_or_else(|| NEVec::new("a step nobody planned"))?;
        needed(position, needs).is_subset(&ended.borrow()).ok_or_else(|| NEVec::new("a step before what it needs"))?;
        (running.borrow_mut().insert(resource.clone()) && !ended.borrow().contains(&resource)).ok_or_else(|| NEVec::new("a step that runs twice"))?;
        (running.borrow().len() <= bound.get()).ok_or_else(|| NEVec::new("more steps at once than the bound"))?;
        for _ in 0..*pauses {
            yield_now().await;
        }
        running.borrow_mut().remove(&resource);
        ended.borrow_mut().insert(resource);
        (!fails).then(|| vec![String::new()]).ok_or_else(|| NEVec::new("drawn"))
    });
    let applied = Builder::new_current_thread().build()?.block_on(applying);
    let (Applied { completed, failed, withheld }, mut causes) = (&applied, BTreeMap::<Resource, BTreeSet<&Resource>>::new());
    prop_assert!(failed.iter().all(|(_, failure)| *failure == "drawn"), "{failed:?}");
    for (position, (needs, fails, _)) in drawn.iter().enumerate() {
        let resource = named(position);
        let awaited = needed(position, needs).iter().filter_map(|need| causes.get(need)).flatten().copied().collect::<BTreeSet<_>>();
        let own = failed.iter().map(|(subject, _)| subject).filter(|subject| *fails && **subject == resource);
        let expected = own.chain(awaited).collect::<BTreeSet<_>>();
        prop_assert_eq!(applied.causes(resource.name()).map(|(cause, _)| cause).collect::<BTreeSet<_>>(), expected.clone(), "what kept {}", resource);
        causes.insert(resource.clone(), expected);
        let unmet = needed(position, needs).into_iter().filter(|need| !completed.contains_key(need)).collect::<BTreeSet<_>>();
        let outcome = (completed.contains_key(&resource), failed.iter().any(|(held, _)| *held == resource), withheld.get(&resource).cloned().unwrap_or_default());
        prop_assert_eq!(outcome, (unmet.is_empty() && !fails, unmet.is_empty() && *fails, unmet), "{}", resource);
    }
}

#[rstest]
#[case::a_port_that_docker_chose(
    on(HostConfig { port_bindings: Some([("80/tcp".to_owned(), Some(vec![PortBinding::default()]))].into()), ..HostConfig::default() }),
    Some(Interruption::Connections)
)]
#[case::a_folder_that_both_only_read(reading("/srv", false), Some(Interruption::Connections))]
#[case::a_folder_with_writable_mounts_below_it(reading("/srv", true), Some(Interruption::Service))]
#[case::a_folder_inside_the_one_it_binds(
    on(HostConfig { binds: Some(vec!["/srv:/data".to_owned()]), ..HostConfig::default() }),
    Some(Interruption::Service),
    on(mounting(mount(MountType::BIND, "/srv/orders")))
)]
#[case::another_folder_of_the_same_volume(storing_in("pages"), Some(Interruption::Connections), storing_in("orders"))]
#[case::a_folder_inside_the_one_of_a_volume(storing_in("orders/today"), Some(Interruption::Service), storing_in("orders"))]
#[case::a_device(
    on(HostConfig { devices: Some(vec![DeviceMapping { path_on_host: Some("/dev/ttyUSB0".to_owned()), ..DeviceMapping::default() }]), ..HostConfig::default() }),
    Some(Interruption::Service)
)]
#[case::a_gpu(
    on(HostConfig { device_requests: Some(vec![DeviceRequest { device_ids: Some(vec!["nvidia.com/gpu=0".to_owned()]), ..DeviceRequest::default() }]), ..HostConfig::default() }),
    Some(Interruption::Service)
)]
#[case::the_network_of_the_host(on(HostConfig { network_mode: Some("host".to_owned()), ..HostConfig::default() }), Some(Interruption::Service))]
#[case::the_network_of_another_container(on(HostConfig { network_mode: Some("container:cache".to_owned()), ..HostConfig::default() }), Some(Interruption::Service))]
#[case::the_mounts_of_another_container(on(HostConfig { volumes_from: Some(vec!["cache".to_owned()]), ..HostConfig::default() }), Some(Interruption::Service))]
#[case::a_reserved_address(joined(web(Service { .. }), reserving(7)), Some(Interruption::Service))]
#[case::what_its_caller_says_it_shares(ContainerSpec { order: Some(Order::StopFirst), ..web(Service { .. }) }, Some(Interruption::Service))]
#[case::a_port_its_caller_never_gives_up(ContainerSpec { order: Some(Order::StartFirst), ..web(Service { port: Some(8001), .. }) }, None)]
#[case::what_it_removes_once_it_stops(ContainerSpec { keeps_predecessor: true, ..on(HostConfig { auto_remove: Some(true), ..HostConfig::default() }) }, None)]
#[case::the_start_its_caller_leaves_out(ContainerSpec { started: false, ..web(Service { .. }) }, Some(Interruption::Service))]
fn a_version_interrupts_the_service_for_what_its_predecessor_holds_alone(
    #[case] version: ContainerSpec,
    #[case] want: Option<Interruption>,
    #[case(opt)] former: Option<ContainerSpec>,
) -> Result<(), Box<dyn Error>> {
    let numbered = |number: u8, mut version: ContainerSpec| {
        version.body.env = Some(vec![format!("REVISION={number}")]);
        version
    };
    let held = observed(&[numbered(0, former.unwrap_or_else(|| version.clone()))])?;
    let interruption = match planned(&numbered(1, version).into(), &held) {
        Err(DockerError::Unretainable { .. }) => None,
        planned => planned?.steps.iter().map(|step| step.interruption).max(),
    };
    assert_eq!(interruption, want);
    Ok(())
}

#[rstest]
#[case::a_version_after_one_that_ended(Service { port: Some(8001), .. }, State::Exited(FAILED), Some(Service { port: Some(8001), revision: 1, .. }), Interruption::None)]
#[case::a_network_that_a_running_container_joins(Service { .. }, State::Running, Some(Service { is_shared: true, .. }), Interruption::None)]
#[case::a_network_that_a_running_container_leaves(Service { is_shared: true, .. }, State::Running, Some(Service { .. }), Interruption::Connections)]
#[case::a_container_nobody_declares(Service { .. }, State::Running, None, Interruption::Service)]
#[case::a_stopped_container_nobody_declares(Service { .. }, State::Exited(FAILED), None, Interruption::None)]
fn a_plan_says_what_a_change_interrupts(#[case] before: Service, #[case] state: State, #[case] after: Option<Service>, #[case] want: Interruption) -> Result<(), Box<dyn Error>> {
    let planned = planned(&converging(after.map(web)), &holding(&web(before), |held| held.state = state)?)?;
    assert_eq!(planned.steps.iter().map(|step| step.interruption).max(), Some(want), "{planned:?}");
    Ok(())
}

#[rstest]
#[case::the_first_changes(1, &[Some(Order::StopFirst); 2])]
#[case::the_last_alone_changes(0, &[Some(Order::StartFirst)])]
fn the_last_member_of_a_set_alone_is_replaced_without_an_interruption(#[case] store: u8, #[case] want: &[Option<Order>]) -> Result<(), Box<dyn Error>> {
    let set = |store, web| [("store", store), ("web", web)].map(|(name, revision)| spec(name, Service { revision, .. }));
    let [first, last] = set(store, 1);
    let planned = planned(&Desired { containers: vec![nev![first, last]], .. }, &observed(&set(0, 0))?)?;
    assert_eq!(planned.installed().map(|member| member.order).collect::<Vec<_>>(), want);
    Ok(())
}

#[test]
fn a_container_nobody_declares_serves_until_a_new_one_is_ready() -> Result<(), Box<dyn Error>> {
    let planned = planned(&converging([spec("api", Service { .. })]), &observed(&[web(Service { .. })])?)?;
    assert!(planned.step(&named("web")).is_some_and(|step| step.needs.contains(&named("api"))), "{planned:?}");
    Ok(())
}

// --- [RESOURCES]

#[rstest]
#[case::as_stated(Some("/srv/orders"), "/srv/orders", None)]
#[case::of_another_folder(Some("/srv/orders"), "/srv/pages", Some(ConflictReason::Settings(nev!["Options".to_owned()])))]
#[case::of_a_folder_nobody_stated(None, "/srv/pages", None)]
fn a_volume_that_exists_with_other_options_is_refused(#[case] stated: Option<&str>, #[case] held: &str, #[case] want: Option<ConflictReason>) -> Result<(), Box<dyn Error>> {
    let mut web = web(Service { volume: Some("orders"), .. });
    let options = MountVolumeOptions { driver_config: stated.map(|path| directory(Path::new(path))).transpose()?, ..MountVolumeOptions::default() };
    web.body.host_config.iter_mut().flat_map(|host| host.mounts.iter_mut().flatten()).for_each(|mount| mount.volume_options = Some(options.clone()));
    let current = Observation { volumes: vec![volume(&project(), held)?], ..observed(&[])? };
    assert_eq!(refused(planned(&web.into(), &current))?, want.map(|reason| (project().container_name("orders"), reason)).into_iter().collect());
    Ok(())
}

#[rstest]
#[case::as_stated_where_the_kernel_has_no_ipv6(true, None)]
#[case::without_ipv6(false, Some(ConflictReason::Settings(nev!["EnableIPv6".to_owned()])))]
fn a_network_that_was_created_with_other_settings_is_refused(#[case] stated: bool, #[case] want: Option<ConflictReason>) -> Result<(), Box<dyn Error>> {
    let request = NetworkCreateRequest { enable_ipv6: Some(stated), ..project().network() };
    let held = Network { enable_ipv6: Some(false), ..network("network", request)? };
    let current = Observation { networks: vec![held], ..observed(&[])? };
    assert_eq!(refused(planned(&web(Service { .. }).into(), &current))?, want.map(|reason| (project().network().name, reason)).into_iter().collect());
    Ok(())
}

#[test]
fn a_volume_outlasts_the_session_whose_container_mounts_it_first() -> Result<(), Box<dyn Error>> {
    let web = ContainerSpec { owner: Some(session("1.4.2")), ..web(Service { volume: Some("orders"), .. }) };
    let planned = planned(&web.into(), &observed(&[])?)?;
    let labels = project().volume(String::new(), "web", None).labels;
    assert_matches!(planned.step(&Resource::Volume(project().container_name("orders"))), Some(Step { change: Change::CreateVolume(request), .. }) if request.labels == labels);
    Ok(())
}

#[rstest]
#[case::a_running_container_leaves_it(Some(web(Service { .. })), &[("web", "shared")], true)]
#[case::the_container_on_it_is_replaced(Some(web(Service { revision: 1, .. })), &[("web", "shared")], true)]
#[case::the_former_version_stays_on_it(Some(ContainerSpec { keeps_predecessor: true, ..web(Service { revision: 1, .. }) }), &[("web", "shared")], false)]
#[case::nobody_declares_the_container_on_it(None, &[("web", "shared")], true)]
#[case::a_stranger_is_on_it(None, &[("web", "shared"), ("stranger", "shared")], false)]
#[case::a_stranger_has_yet_to_start_on_it(None, &[("web", "shared"), ("stranger", "")], false)]
#[case::a_stranger_is_on_another_one_of_that_name(None, &[("web", "shared"), ("stranger", "other")], true)]
fn a_network_goes_in_the_plan_in_which_its_last_container_leaves_it(#[case] next: Option<ContainerSpec>, #[case] members: &[(&str, &str)], #[case] is_removed: bool) -> Result<(), Box<dyn Error>> {
    let name = shared().name(&project().namespace);
    let member = |&(id, network): &(&str, &str)| {
        let networks = [(name.clone(), EndpointSettings { network_id: Some(network.to_owned()), ..EndpointSettings::default() })].into();
        ContainerSummary { id: Some(id.to_owned()), network_settings: Some(ContainerSummaryNetworkSettings { networks: Some(networks) }), ..ContainerSummary::default() }
    };
    let mut current = observed(&[web(Service { is_shared: true, .. })])?;
    current.networks.push(network("shared", NetworkCreateRequest { name: name.clone(), ..project().network() })?);
    current.listed = members.iter().map(member).collect();
    let planned = planned(&converging(next), &current)?;
    let removal = planned.step(&Resource::Network(name)).map(|step| (step.is_removal(), step.needs.clone()));
    assert_eq!(removal, is_removed.then(|| (true, BTreeSet::from([named("web")]))));
    Ok(())
}

#[test]
fn a_network_from_outside_the_project_is_neither_created_nor_removed_though_it_has_the_labels_of_the_project() -> Result<(), Box<dyn Error>> {
    let project = Project { external_network: Some("company".to_owned()), ..project() };
    let web = ContainerSpec::service(&project, "web", IMAGES.curl.clone(), &[], ContainerCreateBody::default());
    let company = Network { id: Some("company".to_owned()), name: Some("company".to_owned()), labels: Some(project.labels()), ..Network::default() };
    let joining = Plan::new(&project, &converging([web]), &observed(&[])?)?;
    let leaving = Plan::new(&project, &converging([]), &Observation { networks: vec![company], ..observed(&[])? })?;
    let networks = iter::chain(&joining.steps, &leaving.steps).filter(|step| matches!(step.resources.first(), Resource::Network(_)));
    assert_eq!(networks.collect::<Vec<_>>(), Vec::<&Step>::new());
    Ok(())
}

#[rstest]
#[case::of_the_session_of_an_earlier_engine(project().owned_by(session("1.4.2")), |_: Option<&str>| ConflictReason::Session(session("1.4.2")))]
#[case::of_somebody_outside_the_project(Project { name: "reports".to_owned(), ..project() }, |id: Option<&str>| ConflictReason::Outside(id.map(str::to_owned)))]
fn what_somebody_else_holds_is_refused_with_what_to_end_or_rename(#[case] holder: Project, #[case] reason: fn(Option<&str>) -> ConflictReason) -> Result<(), Box<dyn Error>> {
    let next = project().owned_by(session("1.5.0"));
    let version = ContainerSpec { owner: next.owner.clone(), ..web(Service { volume: Some("orders"), .. }) };
    let listed = vec![ContainerSummary { id: Some("web".to_owned()), names: Some(vec!["/plan.shop.web".to_owned()]), labels: Some(holder.labels()), ..ContainerSummary::default() }];
    let (networks, volumes) = (vec![network("network", NetworkCreateRequest { name: next.network().name, ..holder.network() })?], vec![volume(&holder, "/srv/orders")?]);
    let refused = refused(Plan::new(&next, &version.into(), &Observation { listed, networks, volumes, ..observed(&[])? }))?;
    let ids = [("plan.shop", Some("network")), ("plan.shop.orders", None), ("plan.shop.web", Some("web"))];
    assert_eq!(refused, ids.map(|(name, id)| (name.to_owned(), reason(id))).into());
    Ok(())
}

// --- [REPLACEMENT]

#[rstest]
#[case::provenance(|spec: ContainerSpec| ContainerSpec { provenance: provenance("two"), ..spec }, false)]
#[case::a_file_its_owner_updates(|spec: ContainerSpec| ContainerSpec { uploads: files("one", "two"), ..spec }, false)]
#[case::the_time_to_drain(|spec: ContainerSpec| ContainerSpec { drain: Duration::from_secs(30), ..spec }, false)]
#[case::a_file(|spec: ContainerSpec| ContainerSpec { uploads: files("two", "one"), ..spec }, true)]
#[case::the_probe(|spec: ContainerSpec| ContainerSpec { probe: Probe { within: Duration::from_secs(30), .. }, ..spec }, true)]
#[case::the_identity(|spec: ContainerSpec| ContainerSpec { identity: "api".to_owned(), ..spec }, true)]
fn a_container_is_replaced_for_what_its_program_would_notice_alone(#[case] change: fn(ContainerSpec) -> ContainerSpec, #[case] is_replaced: bool) -> Result<(), Box<dyn Error>> {
    let plain = ContainerSpec { uploads: files("one", "one"), provenance: provenance("one"), ..web(Service { .. }) };
    let step = on_web(&change(plain.clone()).into(), &observed(&[plain])?)?;
    let predecessor = step.members().iter().find_map(|member| member.predecessor.as_deref());
    assert_eq!((step.is_unchanged(), predecessor), (!is_replaced, is_replaced.then_some("web")), "{step:?}");
    Ok(())
}

#[rstest]
#[case::dead(|held: &mut Container| held.state = State::Dead(FAILED), Difference::Dead)]
#[case::recreated_network(
    |held: &mut Container| {
        let networks = held.inspection.network_settings.iter_mut().flat_map(|settings| settings.networks.iter_mut().flat_map(HashMap::values_mut));
        networks.for_each(|endpoint| endpoint.network_id = Some("previous".to_owned()));
    },
    Difference::NETWORKS
)]
#[case::image_of_somebody_who_kept_the_labels(|held: &mut Container| held.inspection.image = Some(format!("sha256:{}", "0".repeat(64))), Difference::IMAGE)]
#[case::added_memory_limit(|held: &mut Container| held.inspection.host_config.get_or_insert_default().memory = Some(67_108_864), Difference::Field("HostConfig.Memory".into()))]
#[case::another_image_while_somebody_has_paused_it(|held: &mut Container| (held.state, held.inspection.image) = (State::Paused, Some("another".to_owned())))]
fn what_happened_to_a_container_is_the_reason_to_replace_it(#[case] edit: fn(&mut Container), #[case(opt)] reason: Option<Difference>) -> Result<(), Box<dyn Error>> {
    let web = web(Service { .. });
    let step = on_web(&web.clone().into(), &holding(&web, edit)?)?;
    assert_eq!((step.is_unchanged(), differences(&step)), (reason.is_none(), reason.iter().collect()), "{step:?}");
    Ok(())
}

// --- [NETWORKS]

#[rstest]
#[case::to_a_new_one_once_it_moved(&[("web", 7)], &[&["web"][..], &["api"][..]])]
#[case::to_one_that_gives_up_its_own(&[("web", 7), ("api", 8)], &[&["api", "web"][..]])]
fn an_address_goes_from_one_container(#[case] before: &[(&str, u8)], #[case] want: &[&[&str]]) -> Result<(), Box<dyn Error>> {
    let at = |&(name, host): &(&str, u8)| joined(spec(name, Service { .. }), reserving(host));
    let plan = planned(&converging([("web", 8), ("api", 7)].iter().map(at)), &observed(&before.iter().map(at).collect::<Vec<_>>())?)?;
    let changed = plan.steps.iter().map(|step| step.resources.iter().filter_map(service).sorted().collect::<Vec<_>>());
    assert_eq!(changed.filter(|names| !names.is_empty()).collect::<Vec<_>>(), want, "{plan:?}");
    Ok(())
}

#[test]
fn a_container_that_no_longer_reserves_its_address_is_replaced_once_another_one_takes_it() -> Result<(), Box<dyn Error>> {
    let held = observed(&[joined(spec("web", Service { .. }), reserving(7))])?;
    let wanted = [("web", EndpointSettings::default()), ("api", reserving(7))].map(|(name, endpoint)| joined(spec(name, Service { .. }), endpoint));
    let plan = planned(&converging(wanted), &held)?;
    assert_eq!(plan.replacement(&project().container_name("web")).map(|web| web.reasons.as_slice()), Some(&[Difference::NETWORKS][..]), "{plan:?}");
    assert!(plan.step(&named("api")).is_some_and(|api| api.needs.contains(&named("web"))), "{plan:?}");
    Ok(())
}

#[rstest]
#[case::an_address_it_reserves(EndpointSettings::default(), reserving(7), true)]
#[case::an_address_it_no_longer_reserves(reserving(7), EndpointSettings::default(), false)]
#[case::an_alias(EndpointSettings::default(), EndpointSettings { aliases: Some(vec!["web".to_owned()]), ..EndpointSettings::default() }, true)]
#[case::a_link(EndpointSettings::default(), EndpointSettings { links: Some(vec!["cache:store".to_owned()]), ..EndpointSettings::default() }, true)]
#[case::a_priority_it_no_longer_states(EndpointSettings { gw_priority: Some(5), ..EndpointSettings::default() }, EndpointSettings::default(), true)]
#[case::a_driver_option_it_no_longer_states(
    EndpointSettings { driver_opts: Some([("com.docker.network.endpoint.ifname".to_owned(), "shop0".to_owned())].into()), ..EndpointSettings::default() },
    EndpointSettings::default(),
    true
)]
fn a_running_container_takes_what_its_endpoint_states(#[case] held: EndpointSettings, #[case] stated: EndpointSettings, #[case] is_taken: bool) -> Result<(), Box<dyn Error>> {
    let [former, next] = [held, stated.clone()].map(|endpoint| joined(web(Service { .. }), endpoint));
    let joins = is_taken.then(|| Adjustment::Networks(Membership { joins: [(project().network().name, stated)].into(), ..Membership::default() }));
    assert_matches!(on_web(&next.into(), &observed(&[former])?)?.change, Change::Keep { adjustments, .. } if adjustments == joins.as_slice());
    Ok(())
}

#[rstest]
#[case::the_default_alone(None, &["bridge"], &[], &[])]
#[case::one_it_joined_before(None, &["bridge", "reports"], &["reports"], &[])]
#[case::one_in_place_of_the_default(None, &["reports"], &[], &[Difference::NETWORKS])]
#[case::the_network_of_the_host(Some("host"), &["host"], &[], &[])]
#[case::the_network_of_another_container(Some("container:cache"), &[], &[], &[])]
fn a_container_that_declares_no_network_has_the_one_of_its_mode(
    #[case] mode: Option<&str>,
    #[case] attached: &[&str],
    #[case] left: &[&str],
    #[case] reasons: &[Difference],
) -> Result<(), Box<dyn Error>> {
    let mut web = on(HostConfig { network_mode: mode.map(str::to_owned), ..HostConfig::default() });
    web.body.networking_config = None;
    let networks = attached.iter().map(|name| ((*name).to_owned(), EndpointSettings::default())).collect();
    let held = holding(&web, |web| web.inspection.network_settings.get_or_insert_default().networks = Some(networks))?;
    let step = on_web(&web.into(), &held)?;
    let memberships = step.adjustments().iter().filter_map(|adjustment| if let Adjustment::Networks(membership) = adjustment { Some(membership) } else { None });
    let leaves = memberships.flat_map(|membership| &membership.leaves).map(String::as_str).collect::<Vec<_>>();
    assert_eq!((leaves, differences(&step)), (left.to_vec(), reasons.iter().collect()));
    Ok(())
}

#[rstest]
#[case::is_refused(false, Some(ConflictReason::Attached { network: "reports".to_owned() }))]
#[case::stays_where_it_may_have_others(true, None)]
fn a_container_that_somebody_put_on_a_network_of_theirs(#[case] allow_extra_networks: bool, #[case] want: Option<ConflictReason>) -> Result<(), Box<dyn Error>> {
    let web = ContainerSpec { allow_extra_networks, ..web(Service { .. }) };
    let mut held = holding(&web, |web| {
        let networks = web.inspection.network_settings.get_or_insert_default().networks.get_or_insert_default();
        networks.insert("reports".to_owned(), EndpointSettings { network_id: Some("reports".to_owned()), ..EndpointSettings::default() });
    })?;
    held.networks.push(Network { id: Some("reports".to_owned()), name: Some("reports".to_owned()), ..Network::default() });
    assert_eq!(refused(planned(&web.into(), &held))?, want.map(|reason| (project().container_name("web"), reason)).into_iter().collect());
    Ok(())
}

// --- [READINESS]

#[rstest]
#[case::unknown(None, false, None, Some(Adjustment::Probe))]
#[case::recorded(None, true, None, None)]
#[case::healthy(Some(HealthStatusEnum::HEALTHY), false, None, None)]
#[case::unhealthy(Some(HealthStatusEnum::UNHEALTHY), true, None, Some(Adjustment::Probe))]
#[case::recorded_before_it_started_again(None, true, Some(Duration::from_mins(1)), Some(Adjustment::Probe))]
#[case::recorded_and_running_past_its_startup(None, true, Some(Duration::from_mins(1) + Duration::from_nanos(1)), None)]
fn health_and_recorded_readiness_decide_the_port_probe(
    #[case] status: Option<HealthStatusEnum>,
    #[case] is_recorded: bool,
    #[case] since_restart: Option<Duration>,
    #[case] want: Option<Adjustment>,
) -> Result<(), Box<dyn Error>> {
    let web = ContainerSpec { probe: Probe { port: Some(PORT), .. }, ..web(Service { .. }) };
    let restarted = Timestamp::constant(1_795_512_600, 0);
    let held = holding(&web, |held| {
        held.inspection.state.get_or_insert_default().health = Some(Health { status, ..Health::default() });
        (held.started, held.finished) = (Some(restarted), since_restart.map(|_| restarted));
    })?;
    let held = Observation { time: restarted.checked_add(since_restart.unwrap_or_default())?, ..held };
    let desired = Desired { serving: is_recorded.then(|| "web".to_owned()).into_iter().collect(), ..web.into() };
    assert_matches!(on_web(&desired, &held)?.change, Change::Keep { adjustments, .. } if adjustments == want.as_slice());
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::what_it_states([Some("second"); 3], State::Running, Ok(&[][..]))]
#[case::the_revision_before_and_a_former_file([Some("first"), Some("first"), Some("second")], State::Running, Ok(&["/app/main", "/etc/key"][..]))]
#[case::files_of_an_interrupted_update([Some("second"), None, None], State::Running, Ok(&["/etc/key", "/etc/seen"][..]))]
#[case::a_former_file_while_it_is_paused([Some("second"), Some("first"), Some("second")], State::Paused, Ok(&[][..]))]
#[case::another_revision([Some("third"), Some("second"), Some("second")], State::Running, Err(Difference::Files))]
#[case::the_revision_of_an_interrupted_update([None, Some("second"), Some("second")], State::Running, Err(Difference::Files))]
#[case::a_former_file_once_it_stopped([Some("second"), Some("first"), Some("second")], State::Exited(FAILED), Err(Difference::Files))]
fn changed_files_reach_a_running_container_and_replace_any_other(#[case] held: [Option<&str>; 3], #[case] state: State, #[case] want: Result<&[&str], Difference>) -> Result<(), Box<dyn Error>> {
    let update = FileUpdate { uploads: vec![upload("/app/main", "second", UploadChange::Recreate)], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let uploads = vec![upload("/etc/key", "second", UploadChange::Reload), upload("/etc/seen", "second", UploadChange::Replace)];
    let web = ContainerSpec { revision: Some(revision), uploads, ..web(Service { .. }) };
    let contents = iter::zip(["/", "/etc/key", "/etc/seen"], held).map(|(path, text)| (path.to_owned(), text.map(|text| sha256(text.as_bytes())))).collect::<BTreeMap<_, _>>();
    let current = Observation { contents: [("web".to_owned(), contents.into())].into(), ..holding(&web, |held| held.state = state)? };
    let step = on_web(&web.into(), &current)?;
    let edits = step.adjustments().iter().filter_map(|adjustment| if let Adjustment::Files(edit) = adjustment { Some(&edit.files) } else { None });
    let paths = edits.flat_map(|update| iter::chain(update.uploads.iter().map(|upload| upload.path.as_str()), update.removed.iter().map(String::as_str))).collect::<Vec<_>>();
    assert_eq!(if step.members().is_empty() { Ok(paths) } else { Err(differences(&step)) }, want.as_ref().map(|paths| paths.to_vec()).map_err(|difference| vec![difference]));
    Ok(())
}

#[test]
fn a_member_starts_after_the_files_of_the_one_before_it_changed() -> Result<(), Box<dyn Error>> {
    let store = ContainerSpec { uploads: vec![upload("/etc/key", "second", UploadChange::Replace)], ..spec("store", Service { .. }) };
    let contents = BTreeMap::from([("/etc/key".to_owned(), Some(sha256(b"first")))]).into();
    let current = Observation { contents: [("store".to_owned(), contents)].into(), ..observed(slice::from_ref(&store))? };
    let planned = planned(&Desired { containers: vec![nev![store, web(Service { .. })]], .. }, &current)?;
    assert_eq!(planned.step(&named("web")).map(|step| step.needs.contains(&named("store"))), Some(true), "{planned:?}");
    Ok(())
}
