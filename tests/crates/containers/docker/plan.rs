use core::{assert_matches, cell::RefCell, error::Error, iter, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, EndpointIpamConfig, EndpointSettings, Health, HealthStatusEnum, HostConfig, Mount, MountType, MountVolumeOptions, Network,
    NetworkingConfig, Volume,
};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Container, Exit, Provenance, Revision, State, succession::Order, temporary::IMAGES};
use zirbana_docker::networks::Membership;
use zirbana_docker::projects::plan::{Adjustment, Change, Desired, Interruption, Plan, Provision, Step};
use zirbana_docker::volumes::directory;
use zirbana_docker::{ConflictReason, ContainerSpec, DockerError, Label, Namespace, Owner, Project, Resource, SharedNetwork};
use zirbana_docker::{containers::comparison::Difference, containers::health::Probe, projects::Observation};
use zirbana_registry::sha256;

// --- [FIXTURES] ------------------------------------------------------------------------

const FAILED: Exit = Exit { status: 1, cause: None };
const PORT: NonZero<u16> = NonZero::new(80).unwrap();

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

fn planned(desired: &Desired, observed: &Observation) -> Result<Plan, DockerError> { Plan::new(&project(), desired, observed) }

fn converging(specs: impl IntoIterator<Item = ContainerSpec>) -> Desired { Desired { containers: specs.into_iter().map(NEVec::new).collect(), .. } }

fn service(resource: &Resource) -> Option<&str> { if let Resource::Container(name) = resource { name.rsplit('.').next() } else { None } }

fn orders(plan: &Plan) -> Vec<Option<Order>> { plan.installed().map(|member| member.order).collect() }

fn differences(step: &Step) -> Vec<&Difference> { step.members().iter().flat_map(|member| &member.reasons).collect() }

fn on_web(desired: &Desired, observed: &Observation) -> Result<Step, Box<dyn Error>> { Ok(planned(desired, observed)?.step(&container_named("web")).cloned().ok_or("web is not planned")?) }

fn refused(planned: Result<Plan, DockerError>) -> Result<BTreeMap<String, ConflictReason>, DockerError> {
    match planned {
        Err(DockerError::Conflict(conflicts)) => Ok(conflicts.into_iter().map(|conflict| (conflict.resource.name().to_owned(), conflict.reason)).collect()),
        planned => planned.map(|_| BTreeMap::new()),
    }
}

fn holding(specs: &[ContainerSpec], edit: impl FnOnce(&mut Container)) -> Result<Observation, Box<dyn Error>> {
    let mut held = observed(specs)?;
    edit(held.containers.first_mut().ok_or("missing web container")?);
    Ok(held)
}

fn shared() -> SharedNetwork { SharedNetwork { owner: project().name, peer: "reports".to_owned() } }

fn web(service: Service) -> ContainerSpec { spec("web", service) }

fn spec(name: &str, Service { port, volume, revision, is_shared }: Service) -> ContainerSpec {
    let project = project();
    let mount = |named: &str| vec![Mount { typ: Some(MountType::VOLUME), source: Some(project.container_name(named)), target: Some("/data".to_owned()), ..Mount::default() }];
    let host_config = Some(HostConfig { mounts: volume.map(mount), ..HostConfig::default() });
    let body = ContainerCreateBody { env: Some(vec![format!("REVISION={revision}")]), host_config, ..ContainerCreateBody::default() };
    let ports = port.map(|fixed| (PORT, NonZero::new(fixed)));
    let spec = ContainerSpec { probe: Probe { .. }, ..ContainerSpec::service(&project, name, IMAGES.curl.clone(), ports.as_slice(), body) };
    spec.sharing(&project, is_shared.then(shared))
}

fn joined(mut spec: ContainerSpec, endpoint: EndpointSettings) -> ContainerSpec {
    spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project().network().name, endpoint)])) });
    spec
}

fn running(spec: &ContainerSpec) -> io::Result<Container> {
    let ports = spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
    let mounted = |volume: &str| json!({ "Type": "volume", "Name": volume, "Source": format!("/var/lib/docker/volumes/{volume}/_data"), "Destination": "/data", "RW": true });
    let endpoints = spec.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten());
    let networks = endpoints
        .map(|(name, endpoint)| (name.clone(), EndpointSettings { network_id: Some("network".to_owned()), ip_address: Some("172.30.0.9".to_owned()), ..endpoint.clone() }))
        .collect::<HashMap<_, _>>();
    let project = project();
    let mut labels = spec.labels(&project).map_err(io::Error::other)?;
    labels.insert(project.namespace.key(Label::Inherited), sha256(b"[]").digest().to_owned());
    let health = json!({ "StartPeriod": 60_000_000_000_u64, "StartInterval": 250_000_000 });
    let report = json!({
        "Id": spec.identity, "Name": spec.name, "Image": spec.image.digest, "State": { "Status": "running" },
        "Config": { "Labels": labels, "Entrypoint": spec.body.entrypoint, "Env": spec.body.env, "Healthcheck": health },
        "HostConfig": spec.body.host_config, "Mounts": spec.volumes().map(mounted).collect::<Vec<_>>(), "NetworkSettings": { "Ports": ports, "Networks": networks },
    });
    container(report)
}

fn container(report: Value) -> io::Result<Container> { serde_path_to_error::deserialize::<_, ContainerInspectResponse>(report).map_err(io::Error::other)?.try_into().map_err(io::Error::other) }

fn observed(specs: &[ContainerSpec]) -> io::Result<Observation> {
    let project = project();
    let namespace = &project.namespace;
    let separate = [Label::Manager, Label::Session].map(|label| {
        let labels = HashMap::from([(namespace.key(Label::Project), project.name.as_str()), (namespace.key(label), "other")]);
        container(json!({ "Id": namespace.key(label), "Name": namespace.key(label), "State": { "Status": "running" }, "Config": { "Labels": labels } }))
    });
    let containers = specs.iter().map(running).chain(separate).collect::<io::Result<_>>()?;
    let networks = (!specs.is_empty()).then(|| network(&project, "network", &project.network().name)).transpose()?.into_iter().collect();
    Ok(Observation { project, containers, networks, .. })
}

fn network(project: &Project, id: &str, name: &str) -> io::Result<Network> {
    let network = project.network();
    serde_path_to_error::deserialize(json!({ "Id": id, "Name": name, "Labels": network.labels, "Driver": network.driver, "Options": network.options })).map_err(io::Error::other)
}

fn volume(project: &Project, name: &str, folder: &str) -> Result<Volume, Box<dyn Error>> {
    let volume = project.volume(name.to_owned(), "web", Some(directory(Path::new(folder))?));
    let volume = json!({ "Name": volume.name, "Driver": volume.driver, "Mountpoint": "/var/lib/docker", "Labels": volume.labels, "Scope": "local", "Options": volume.driver_opts });
    Ok(serde_path_to_error::deserialize(volume)?)
}

fn session(engine: &str) -> Owner { Owner { home: "home".to_owned(), session: "shop".to_owned(), engine: engine.to_owned() } }

fn ran(name: &str, project: &Project) -> Result<HashMap<String, String>, Box<dyn Error>> { Ok(web(Service { .. }).invocation(project, name.to_owned(), []).labels(project)?) }

fn container_named(name: &str) -> Resource { Resource::Container(project().container_name(name)) }

fn provenance(revision: &str) -> Provenance { Provenance { labels: [("revision".to_owned(), revision.to_owned())].into(), variables: [("REVISION".to_owned(), revision.to_owned())].into() } }

fn files(read: &[u8], updated_by_its_owner: &[u8]) -> Vec<Upload> {
    let upload = |path: &str, bytes: &[u8], on_change| Upload { path: path.to_owned(), bytes: bytes.to_vec().into(), on_change, .. };
    vec![upload("/etc/read", read, UploadChange::Recreate), upload("/etc/updated", updated_by_its_owner, UploadChange::Keep)]
}

fn in_folder(folder: &str) -> Value { json!({ "Mounts": [{ "Type": "volume", "Source": "orders", "Target": "/data", "VolumeOptions": { "Subpath": folder } }] }) }

fn mounted_orders() -> Value { json!([{ "Type": "volume", "Name": "orders", "Destination": "/data", "RW": true }]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDER]

#[property_test]
fn a_plan_converges_and_no_two_containers_hold_a_port_or_a_volume_at_once(
    #[strategy = services()] before: BTreeMap<&'static str, Service>,
    #[strategy = services()] after: BTreeMap<&'static str, Service>,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let specs = |services: &BTreeMap<&str, Service>| services.iter().map(|(name, &service)| spec(name, service)).collect::<Vec<_>>();
    let wanted = specs(&after);
    let plan = planned(&converging(wanted.clone()), &observed(&specs(&before))?)?;
    let (held, broken, turn) = (RefCell::new(before), RefCell::new(Vec::new()), RefCell::new(pauses.into_iter()));
    let apply = async |step: Step| {
        let pause = turn.borrow_mut().next().unwrap_or_default();
        for _ in 0..pause {
            yield_now().await;
        }
        let named = |is_concerned| step.resources.iter().filter(|_| is_concerned).filter_map(service).collect::<BTreeSet<_>>();
        let [leaving, arriving] = [matches!(step.change, Change::Remove(_)), matches!(step.change, Change::Install(_))].map(named);
        let mut beside = held.borrow_mut();
        beside.retain(|name, _| !leaving.contains(name) && !arriving.contains(name));
        let arriving = after.iter().filter(|(name, _)| arriving.contains(*name));
        let is_early = |service: &Service| beside.values().any(|other| service.excludes(other));
        broken.borrow_mut().extend(arriving.clone().filter(|(_, service)| is_early(service)).map(|(name, _)| format!("{name} starts beside {beside:?}")));
        beside.extend(arriving);
        Ok::<_, NEVec<io::Error>>(vec![String::new(); step.resources.len().get()])
    };
    let progress = Builder::new_current_thread().build()?.block_on(plan.execute(const { NonZero::new(4).unwrap() }, apply));
    prop_assert_eq!((held.into_inner(), broken.into_inner(), progress.withheld), (after, Vec::new(), BTreeMap::new()));
    let again = planned(&converging(wanted.clone()), &observed(&wanted)?)?;
    prop_assert_eq!(again.steps.iter().filter(|step| !step.is_unchanged()).collect::<Vec<_>>(), Vec::<&Step>::new(), "a second plan");
}

#[rstest]
#[case::nothing(json!({}), json!([]), Order::StartFirst)]
#[case::a_port_that_docker_chose(json!({ "PortBindings": { "80/tcp": [{ "HostPort": "" }] } }), json!([]), Order::StartFirst)]
#[case::a_fixed_port(json!({ "PortBindings": { "80/tcp": [{ "HostPort": "8001" }] } }), json!([]), Order::StopFirst)]
#[case::a_volume(json!({ "Mounts": [{ "Type": "volume", "Source": "orders", "Target": "/data" }] }), json!([{ "Type": "volume", "Name": "orders", "RW": true }]), Order::StopFirst)]
#[case::a_volume_that_both_only_read(
    json!({ "Mounts": [{ "Type": "volume", "Source": "orders", "Target": "/data", "ReadOnly": true }] }),
    json!([{ "Type": "volume", "Name": "orders", "RW": false }]),
    Order::StartFirst
)]
#[case::a_volume_stated_as_a_bind(json!({ "Binds": ["orders:/data"] }), json!([{ "Type": "volume", "Name": "orders", "RW": true }]), Order::StopFirst)]
#[case::a_folder_inside_the_one_it_mounts(json!({ "Binds": ["/srv:/data"] }), json!([{ "Type": "bind", "Source": "/srv/orders", "RW": true }]), Order::StopFirst)]
#[case::a_folder_that_both_only_read(
    json!({ "Mounts": [{ "Type": "bind", "Source": "/srv", "Target": "/data", "ReadOnly": true }] }),
    json!([{ "Type": "bind", "Source": "/srv", "Destination": "/data", "RW": false }]),
    Order::StartFirst
)]
#[case::a_folder_with_writable_mounts_below_it(
    json!({ "Mounts": [{ "Type": "bind", "Source": "/srv", "Target": "/data", "ReadOnly": true, "BindOptions": { "ReadOnlyNonRecursive": true } }] }),
    json!([{ "Type": "bind", "Source": "/srv", "Destination": "/data", "RW": false }]),
    Order::StopFirst
)]
#[case::a_device(json!({ "Devices": [{ "PathOnHost": "/dev/ttyUSB0", "PathInContainer": "/dev/ttyUSB0", "CgroupPermissions": "rwm" }] }), json!([]), Order::StopFirst)]
#[case::the_network_of_the_host(json!({ "NetworkMode": "host" }), json!([]), Order::StopFirst)]
#[case::the_network_of_another_container(json!({ "NetworkMode": "container:cache" }), json!([]), Order::StopFirst)]
#[case::the_mounts_of_another_container(json!({ "VolumesFrom": ["cache"] }), json!([]), Order::StopFirst)]
#[case::a_reserved_address(json!({}), json!([]), Order::StopFirst, json!({ "IPAMConfig": { "IPv4Address": "172.30.0.7" } }))]
#[case::another_folder_of_the_same_volume(in_folder("pages"), mounted_orders(), Order::StartFirst, _, in_folder("orders"))]
#[case::the_same_folder_of_a_volume(in_folder("orders"), mounted_orders(), Order::StopFirst, _, in_folder("orders"))]
#[case::a_folder_inside_the_one_of_a_volume(in_folder("orders/today"), mounted_orders(), Order::StopFirst, _, in_folder("orders"))]
fn a_version_waits_for_what_its_predecessor_holds(
    #[case] host: Value,
    #[case] mounts: Value,
    #[case] want: Order,
    #[case(default(json!({})))] endpoint: Value,
    #[case(opt)] former: Option<Value>,
) -> Result<(), Box<dyn Error>> {
    let version = |revision, host: &Value| {
        let mut version = joined(web(Service { revision, .. }), serde_path_to_error::deserialize(endpoint.clone())?);
        version.body.host_config = Some(serde_path_to_error::deserialize(host.clone())?);
        Ok::<_, Box<dyn Error>>(version)
    };
    let mounts = serde_path_to_error::deserialize(mounts)?;
    let held = holding(&[version(0, former.as_ref().unwrap_or(&host))?], |web| web.inspection.mounts = mounts)?;
    assert_eq!(orders(&planned(&converging([version(1, &host)?]), &held)?), [Some(want)]);
    Ok(())
}

#[rstest]
#[case::stopped_first_as_its_caller_states(|spec: ContainerSpec| ContainerSpec { order: Some(Order::StopFirst), ..spec }, None, Some(Order::StopFirst))]
#[case::never_interrupted_as_its_caller_states(|spec: ContainerSpec| ContainerSpec { order: Some(Order::StartFirst), ..spec }, Some(8001), None)]
#[case::created_without_a_start(|spec: ContainerSpec| ContainerSpec { started: false, ..spec }, None, Some(Order::StopFirst))]
#[case::kept_although_it_removes_itself(
    |mut spec: ContainerSpec| {
        spec.body.host_config.get_or_insert_default().auto_remove = Some(true);
        ContainerSpec { keeps_predecessor: true, ..spec }
    },
    None,
    None
)]
fn a_declaration_limits_the_order_of_two_versions(#[case] change: fn(ContainerSpec) -> ContainerSpec, #[case] port: Option<u16>, #[case] want: Option<Order>) -> Result<(), Box<dyn Error>> {
    let version = |revision| change(web(Service { port, revision, .. }));
    let decided = match planned(&converging([version(1)]), &observed(&[version(0)])?) {
        Err(DockerError::Unretainable { name }) => Err(name),
        planned => Ok(orders(&planned?)),
    };
    assert_eq!(decided, want.map(|order| vec![Some(order)]).ok_or_else(|| project().container_name("web")));
    Ok(())
}

#[rstest]
#[case::the_first_changes(1, &[Some(Order::StopFirst); 2])]
#[case::the_last_alone_changes(0, &[Some(Order::StartFirst)])]
fn the_last_member_of_a_set_alone_is_replaced_without_an_interruption(#[case] store: u8, #[case] want: &[Option<Order>]) -> Result<(), Box<dyn Error>> {
    let set = |store, web| [("store", store), ("web", web)].map(|(name, revision)| spec(name, Service { revision, .. }));
    let [first, last] = set(store, 1);
    assert_eq!(orders(&planned(&Desired { containers: vec![nev![first, last]], .. }, &observed(&set(0, 0))?)?), want);
    Ok(())
}

#[rstest]
#[case::a_new_container(None, State::Running, Some(Service { .. }), Interruption::None)]
#[case::a_version_beside_the_former(Some(Service { .. }), State::Running, Some(Service { revision: 1, .. }), Interruption::Connections)]
#[case::a_version_that_needs_its_port(Some(Service { port: Some(8001), .. }), State::Running, Some(Service { port: Some(8001), revision: 1, .. }), Interruption::Service)]
#[case::a_version_after_one_that_ended(Some(Service { port: Some(8001), .. }), State::Exited(FAILED), Some(Service { port: Some(8001), revision: 1, .. }), Interruption::None)]
#[case::a_network_that_a_running_container_joins(Some(Service { .. }), State::Running, Some(Service { is_shared: true, .. }), Interruption::None)]
#[case::a_network_that_a_running_container_leaves(Some(Service { is_shared: true, .. }), State::Running, Some(Service { .. }), Interruption::Connections)]
#[case::a_container_nobody_declares(Some(Service { .. }), State::Running, None, Interruption::Service)]
#[case::a_stopped_container_nobody_declares(Some(Service { .. }), State::Exited(FAILED), None, Interruption::None)]
fn a_plan_says_what_a_change_interrupts(#[case] before: Option<Service>, #[case] state: State, #[case] after: Option<Service>, #[case] want: Interruption) -> Result<(), Box<dyn Error>> {
    let mut current = observed(before.map(web).as_slice())?;
    current.containers.iter_mut().take(before.iter().count()).for_each(|held| held.state = state.clone());
    let planned = planned(&converging(after.map(web)), &current)?;
    assert_eq!(planned.steps.iter().map(|step| step.interruption).max().unwrap_or_default(), want, "{planned:?}");
    Ok(())
}

#[rstest]
#[case::once_a_new_one_is_ready(None, [true, false])]
#[case::before_a_new_one_that_needs_its_port(Some(8001), [false, true])]
fn a_container_nobody_declares_goes(#[case] port: Option<u16>, #[case] want: [bool; 2]) -> Result<(), Box<dyn Error>> {
    let planned = planned(&converging([spec("api", Service { port, .. })]), &observed(&[web(Service { port, .. })])?)?;
    let waits = |name, other| planned.step(&container_named(name)).is_some_and(|step| step.needs.contains(&container_named(other)));
    assert_eq!([waits("web", "api"), waits("api", "web")], want, "{planned:?}");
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
    let current = Observation { volumes: vec![volume(&project(), &project().container_name("orders"), held)?], ..observed(&[])? };
    assert_eq!(refused(planned(&converging([web]), &current))?, want.map(|reason| (project().container_name("orders"), reason)).into_iter().collect());
    Ok(())
}

#[test]
fn a_volume_outlasts_the_session_whose_container_mounts_it_first() -> Result<(), Box<dyn Error>> {
    let web = ContainerSpec { owner: Some(session("1.4.2")), ..web(Service { volume: Some("orders"), .. }) };
    let planned = planned(&converging([web]), &observed(&[])?)?;
    let labels = project().volume(String::new(), "web", None).labels;
    assert_matches!(planned.step(&Resource::Volume(project().container_name("orders"))), Some(Step { change: Change::Provide(Provision::Volume(request)), .. }) if request.labels == labels);
    Ok(())
}

#[rstest]
#[case::of_the_project_alone(&["web"], &["plan.shop.web", "plan.shop"])]
#[case::beside_a_stranger(&["web", "stranger"], &["plan.shop.web"])]
fn an_empty_plan_removes_a_network_once_only_its_own_containers_are_on_it(#[case] members: &[&str], #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let network_members = [("network".to_owned(), members.iter().map(|&member| (member.to_owned(), ContainerSummary::default())).collect())].into();
    let planned = planned(&Desired::default(), &Observation { network_members, ..observed(&[web(Service { .. })])? })?;
    assert_eq!(planned.steps.iter().filter(|step| matches!(step.change, Change::Remove(_))).map(|step| step.resources.first().name()).collect::<Vec<_>>(), want);
    Ok(())
}

#[rstest]
#[case::a_running_container_leaves_it(Service { .. }, false, true)]
#[case::the_container_on_it_is_replaced(Service { revision: 1, .. }, false, true)]
#[case::the_former_version_stays_on_it(Service { revision: 1, .. }, true, false)]
fn a_network_goes_in_the_plan_in_which_its_last_container_leaves_it(#[case] next: Service, #[case] keeps_predecessor: bool, #[case] is_removed: bool) -> Result<(), Box<dyn Error>> {
    let (name, member) = (shared().name(&project().namespace), ContainerSummary { labels: Some(project().labels()), ..ContainerSummary::default() });
    let mut current = observed(&[web(Service { is_shared: true, .. })])?;
    current.networks.push(network(&project(), "shared", &name)?);
    current.network_members = ["network", "shared"].map(|id| (id.to_owned(), [("web".to_owned(), member.clone())].into())).into();
    let planned = planned(&converging([ContainerSpec { keeps_predecessor, ..web(next) }]), &current)?;
    let removal = planned.step(&Resource::Network(name)).map(|step| (matches!(step.change, Change::Remove(_)), step.needs.clone()));
    assert_eq!(removal, is_removed.then(|| (true, BTreeSet::from([container_named("web")]))));
    Ok(())
}

#[rstest]
#[case::its_container_goes_first("shop", false, false, None)]
#[case::a_declared_container_mounts_it("shop", true, false, Some(ConflictReason::User("plan.shop.web".to_owned())))]
#[case::a_container_that_clients_use_mounts_it("shop", false, true, Some(ConflictReason::User("plan.shop.web".to_owned())))]
#[case::it_belongs_to_another_project("reports", false, false, Some(ConflictReason::Outside(None)))]
fn a_volume_is_removed_after_what_mounts_it_and_only_where_nobody_else_needs_it(
    #[case] owner: &str,
    #[case] is_declared: bool,
    #[case] is_serving: bool,
    #[case] want: Option<ConflictReason>,
) -> Result<(), Box<dyn Error>> {
    let web = web(Service { volume: Some("orders"), .. });
    let name = project().container_name("orders");
    let current = Observation { volumes: vec![volume(&Project { name: owner.to_owned(), ..project() }, &name, "/srv/orders")?], ..observed(slice::from_ref(&web))? };
    let desired = Desired { removed_volumes: [name.clone()].into(), serving: is_serving.then(|| "web".to_owned()).into_iter().collect(), .. };
    let planned = match planned(&Desired { containers: converging(is_declared.then_some(web)).containers, ..desired }, &current) {
        Err(DockerError::Conflict(conflicts)) => Err(conflicts.first().reason.clone()),
        planned => Ok(planned?.step(&Resource::Volume(name)).map(|step| step.needs.clone())),
    };
    assert_eq!(planned, want.map_or_else(|| Ok(Some(BTreeSet::from([container_named("web")]))), Err));
    Ok(())
}

#[rstest]
#[case::a_run_of_the_project(|project: Project| ran("plan.run.report", &project), "plan.run.report", true)]
#[case::a_container_with_the_labels_of_another_run(|project: Project| ran("plan.run.report", &project), "plan.run.export", false)]
#[case::a_run_of_another_session(|project: Project| ran("plan.run.report", &project.owned_by(session("1.4.2"))), "plan.run.report", false)]
#[case::a_helper(|project: Project| Ok(Project::helper(project.namespace).labels()), "helper", true)]
#[case::another_project(|project: Project| Ok(Project { name: "reports".to_owned(), ..project }.labels()), "reports", false)]
fn a_network_of_the_project_admits_its_runs_and_helpers_alone(
    #[case] labels: fn(Project) -> Result<HashMap<String, String>, Box<dyn Error>>,
    #[case] name: &str,
    #[case] is_admitted: bool,
) -> Result<(), Box<dyn Error>> {
    let member = ContainerSummary { names: Some(vec![format!("/{name}")]), labels: Some(labels(project())?), ..ContainerSummary::default() };
    let network_members = [("network".to_owned(), [("member".to_owned(), member)].into())].into();
    let web = web(Service { .. });
    let planned = planned(&converging([web.clone()]), &Observation { network_members, ..observed(&[web])? });
    assert_eq!(refused(planned)?, (!is_admitted).then(|| (project().network().name, ConflictReason::User("member".to_owned()))).into_iter().collect());
    Ok(())
}

#[test]
fn a_session_on_the_network_of_another_one_is_admitted_and_leaves_the_network_alone() -> Result<(), Box<dyn Error>> {
    let servers = project().owned_by(Owner { session: "servers".to_owned(), ..session("1.4.2") });
    let network = network(&servers, "network", &servers.network().name)?;
    let app = Project { name: "app".to_owned(), external_network: network.name.clone(), ..project() }.owned_by(session("1.4.2"));
    let member = ContainerSummary { labels: Some(app.labels()), ..ContainerSummary::default() };
    let network_members = [("network".to_owned(), [("app".to_owned(), member)].into())].into();
    let beside = Observation { networks: vec![network], network_members, ..observed(&[])? };
    let server = ContainerSpec { owner: servers.owner.clone(), ..web(Service { .. }) };
    for (project, desired) in [(&servers, converging([server])), (&app, Desired::default())] {
        assert_eq!(Plan::new(project, &desired, &beside)?.step(&Resource::Network(servers.network().name)), None, "a plan of {project}");
    }
    Ok(())
}

#[rstest]
#[case::without_a_session(None)]
#[case::by_a_later_engine(Some(session("1.5.0")))]
fn what_a_session_holds_is_refused_with_the_name_of_that_session(#[case] owner: Option<Owner>) -> Result<(), Box<dyn Error>> {
    let (holder, next) = (project().owned_by(session("1.4.2")), Project { owner: owner.clone(), ..project() });
    let version = |owner| ContainerSpec { owner, ..web(Service { volume: Some("orders"), .. }) };
    let (networks, volumes) = (vec![network(&holder, "network", &holder.network().name)?], vec![volume(&holder, &holder.container_name("orders"), "/srv/orders")?]);
    let current = Observation { networks, volumes, ..observed(&[version(holder.owner)])? };
    let refused = refused(Plan::new(&next, &converging([version(owner)]), &current))?;
    assert_eq!(refused, ["plan.shop", "plan.shop.orders", "plan.shop.web"].map(|name| (name.to_owned(), ConflictReason::Session(session("1.4.2")))).into());
    Ok(())
}

// --- [REPLACEMENT]

#[rstest]
#[case::provenance(|spec: ContainerSpec| ContainerSpec { provenance: provenance("two"), ..spec }, false)]
#[case::a_file_its_owner_updates(|spec: ContainerSpec| ContainerSpec { uploads: files(b"one", b"two"), ..spec }, false)]
#[case::the_time_to_drain(|spec: ContainerSpec| ContainerSpec { drain: Duration::from_secs(30), ..spec }, false)]
#[case::a_file(|spec: ContainerSpec| ContainerSpec { uploads: files(b"two", b"one"), ..spec }, true)]
#[case::the_mode_of_a_file(|spec: ContainerSpec| ContainerSpec { uploads: spec.uploads.into_iter().map(|file| Upload { mode: 0o644, ..file }).collect(), ..spec }, true)]
#[case::the_probe(|spec: ContainerSpec| ContainerSpec { probe: Probe { within: Duration::from_secs(30), .. }, ..spec }, true)]
#[case::the_identity(|spec: ContainerSpec| ContainerSpec { identity: "api".to_owned(), ..spec }, true)]
fn a_container_is_replaced_for_what_its_program_would_notice_alone(#[case] change: fn(ContainerSpec) -> ContainerSpec, #[case] is_replaced: bool) -> Result<(), Box<dyn Error>> {
    let plain = ContainerSpec { uploads: files(b"one", b"one"), provenance: provenance("one"), ..web(Service { .. }) };
    let step = on_web(&converging([change(plain.clone())]), &observed(&[plain])?)?;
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
#[case::removed_memory_limit(|held: &mut Container| held.inspection.host_config.get_or_insert_default().memory = Some(67_108_864), Difference::Field("HostConfig.Memory".into()))]
#[case::added_privileges(|held: &mut Container| held.inspection.host_config.get_or_insert_default().privileged = Some(true), Difference::Field("HostConfig.Privileged".into()))]
fn what_somebody_changed_in_a_container_is_the_reason_to_replace_it(#[case] edit: fn(&mut Container), #[case] reason: Difference) -> Result<(), Box<dyn Error>> {
    let web = web(Service { .. });
    assert_eq!(differences(&on_web(&converging([web.clone()]), &holding(&[web], edit)?)?), [&reason]);
    Ok(())
}

// --- [NETWORKS]

#[rstest]
#[case::to_a_new_one_once_it_moved(&[("web", 7)], &[&["web"][..], &["api"][..]])]
#[case::to_one_that_gives_up_its_own(&[("web", 7), ("api", 8)], &[&["api", "web"][..]])]
fn an_address_goes_from_one_container(#[case] before: &[(&str, u8)], #[case] want: &[&[&str]]) -> Result<(), Box<dyn Error>> {
    let at = |&(name, host): &(&str, u8)| {
        let reserved = EndpointIpamConfig { ipv4_address: Some(format!("172.30.0.{host}")), ..EndpointIpamConfig::default() };
        joined(spec(name, Service { .. }), EndpointSettings { ipam_config: Some(reserved), ..EndpointSettings::default() })
    };
    let plan = planned(&converging([("web", 8), ("api", 7)].iter().map(at)), &observed(&before.iter().map(at).collect::<Vec<_>>())?)?;
    let changed = plan.steps.iter().map(|step| step.resources.iter().filter_map(service).sorted().collect::<Vec<_>>());
    assert_eq!(changed.filter(|names| !names.is_empty()).collect::<Vec<_>>(), want, "{plan:?}");
    Ok(())
}

#[rstest]
#[case::an_address_it_reserves(json!({}), json!({ "IPAMConfig": { "IPv4Address": "172.30.0.7" } }), true)]
#[case::an_address_it_no_longer_reserves(json!({ "IPAMConfig": { "IPv4Address": "172.30.0.7" } }), json!({}), false)]
#[case::an_alias(json!({}), json!({ "Aliases": ["web"] }), true)]
#[case::a_link(json!({}), json!({ "Links": ["cache:store"] }), true)]
#[case::a_priority(json!({}), json!({ "GwPriority": 5 }), true)]
#[case::a_priority_it_no_longer_states(json!({ "GwPriority": 5 }), json!({}), true)]
#[case::a_driver_option_it_no_longer_states(json!({ "DriverOpts": { "com.docker.network.endpoint.ifname": "shop0" } }), json!({}), true)]
fn a_running_container_takes_what_its_endpoint_states(#[case] held: Value, #[case] stated: Value, #[case] is_taken: bool) -> Result<(), Box<dyn Error>> {
    let [held, stated] = [held, stated].try_map(serde_path_to_error::deserialize::<_, EndpointSettings>)?;
    let [former, next] = [held, stated.clone()].map(|endpoint| joined(web(Service { .. }), endpoint));
    let joins = is_taken.then(|| Adjustment::Networks(Membership { joins: [(project().network().name, stated)].into(), ..Membership::default() }));
    assert_matches!(on_web(&converging([next]), &observed(&[former])?)?.change, Change::Keep { adjustments, .. } if adjustments == joins.as_slice());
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
    let mut web = web(Service { .. });
    web.body.networking_config = None;
    web.body.host_config = Some(HostConfig { network_mode: mode.map(str::to_owned), ..HostConfig::default() });
    let networks = attached.iter().map(|name| ((*name).to_owned(), EndpointSettings::default())).collect();
    let held = holding(slice::from_ref(&web), |web| web.inspection.network_settings.get_or_insert_default().networks = Some(networks))?;
    let step = on_web(&converging([web]), &held)?;
    let memberships = step.adjustments().iter().filter_map(|adjustment| if let Adjustment::Networks(membership) = adjustment { Some(membership) } else { None });
    let leaves = memberships.flat_map(|membership| &membership.leaves).map(String::as_str).collect::<Vec<_>>();
    assert_eq!((leaves, differences(&step)), (left.to_vec(), reasons.iter().collect()));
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
    let held = holding(slice::from_ref(&web), |held| {
        held.inspection.state.get_or_insert_default().health = Some(Health { status, ..Health::default() });
        (held.started, held.finished) = (Some(restarted), since_restart.map(|_| restarted));
    })?;
    let held = Observation { time: restarted.checked_add(since_restart.unwrap_or_default())?, ..held };
    let desired = Desired { ready: is_recorded.then(|| "web".to_owned()).into_iter().collect(), ..converging([web]) };
    assert_matches!(on_web(&desired, &held)?.change, Change::Keep { adjustments, .. } if adjustments == want.as_slice());
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::what_it_states([Some("second"); 3], State::Running, &[], Ok(Some(Adjustment::Probe)))]
#[case::the_revision_before([Some("first"), Some("second"), Some("second")], State::Running, &["/app/main"], Ok(None))]
#[case::one_former_file([Some("second"), Some("first"), Some("second")], State::Running, &["/etc/key"], Ok(None))]
#[case::the_revision_before_and_a_former_file([Some("first"), Some("first"), Some("second")], State::Running, &["/app/main", "/etc/key"], Ok(None))]
#[case::files_of_an_interrupted_update([Some("second"), None, None], State::Running, &["/etc/key", "/etc/seen"], Ok(None))]
#[case::a_former_file_while_it_is_paused([Some("second"), Some("first"), Some("second")], State::Paused, &[], Ok(None))]
#[case::another_revision([Some("third"), Some("second"), Some("second")], State::Running, &[], Err(Difference::Files))]
#[case::the_revision_of_an_interrupted_update([None, Some("second"), Some("second")], State::Running, &[], Err(Difference::Files))]
#[case::the_revision_before_once_it_stopped([Some("first"), Some("second"), Some("second")], State::Exited(FAILED), &[], Err(Difference::Files))]
#[case::a_former_file_once_it_stopped([Some("second"), Some("first"), Some("second")], State::Exited(FAILED), &[], Err(Difference::Files))]
#[case::a_former_file_while_it_restarts([Some("second"), Some("first"), Some("second")], State::Restarting(FAILED), &[], Err(Difference::Files))]
fn changed_files_reach_a_running_container_and_replace_any_other(
    #[case] held: [Option<&str>; 3],
    #[case] state: State,
    #[case] files: &[&str],
    #[case] outcome: Result<Option<Adjustment>, Difference>,
) -> Result<(), Box<dyn Error>> {
    let upload = |path: &str, on_change| Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), on_change, .. };
    let update = FileUpdate { uploads: vec![upload("/app/main", UploadChange::Recreate)], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let uploads = vec![upload("/etc/key", UploadChange::Reload), upload("/etc/seen", UploadChange::Replace)];
    let web = ContainerSpec { revision: Some(revision), uploads, probe: Probe { port: Some(PORT), .. }, ..web(Service { .. }) };
    let contents = iter::zip(["/", "/etc/key", "/etc/seen"], held).map(|(path, text)| (path.to_owned(), text.map(|text| sha256(text.as_bytes())))).collect::<BTreeMap<_, _>>();
    let current = Observation { contents: [("web".to_owned(), contents.into())].into(), ..holding(slice::from_ref(&web), |held| held.state = state)? };
    let step = on_web(&converging([web]), &current)?;
    let edits = step.adjustments().iter().filter_map(|adjustment| if let Adjustment::Files(edit) = adjustment { Some(&edit.files) } else { None });
    assert_eq!(edits.flat_map(|update| iter::chain(update.uploads.iter().map(|upload| &upload.path), &update.removed)).collect::<Vec<_>>(), files);
    let run = step.adjustments().iter().find(|adjustment| !matches!(adjustment, Adjustment::Files(_)));
    assert_eq!(if step.members().is_empty() { Ok(run) } else { Err(differences(&step)) }, outcome.as_ref().map(Option::as_ref).map_err(|difference| vec![difference]));
    Ok(())
}

#[test]
fn a_member_starts_after_the_files_of_the_one_before_it_changed() -> Result<(), Box<dyn Error>> {
    let key = Upload { path: "/etc/key".to_owned(), bytes: b"second".to_vec().into(), on_change: UploadChange::Replace, .. };
    let [store, web] = [ContainerSpec { uploads: vec![key], ..spec("store", Service { .. }) }, web(Service { .. })];
    let contents = BTreeMap::from([("/etc/key".to_owned(), Some(sha256(b"first")))]).into();
    let current = Observation { contents: [("store".to_owned(), contents)].into(), ..observed(slice::from_ref(&store))? };
    let planned = planned(&Desired { containers: vec![nev![store, web]], .. }, &current)?;
    assert_eq!(planned.step(&container_named("web")).map(|step| step.needs.contains(&container_named("store"))), Some(true), "{planned:?}");
    Ok(())
}
