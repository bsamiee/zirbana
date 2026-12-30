use core::{cell::RefCell, error::Error, net::Ipv4Addr, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, EndpointIpamConfig, EndpointSettings, Health, HealthStatusEnum, HostConfig, Mount, MountType, MountVolumeOptions, Network,
    NetworkingConfig, PortBinding, Volume,
};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::containers::files::{Contents, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Container, Exit, Provenance, Revision, State, succession::Order};
use zirbana_docker::networks::Membership;
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_docker::projects::plan::{Change, Interruption, Plan, Policy, Removal, Run};
use zirbana_docker::volumes::directory;
use zirbana_docker::{ConflictOwner, ContainerSpec, DockerError, Label, Namespace, Owner, Project, Resource, SharedNetwork};
use zirbana_docker::{containers::comparison::Difference, containers::health::Probe, projects::Observation};
use zirbana_registry::sha256;

// --- [FIXTURES] ------------------------------------------------------------------------

const FAILED: Exit = Exit { status: 1, cause: None };
const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Service {
    port: Option<u16>,
    volume: Option<&'static str>,
    revision: u8,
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
            (name, Service { port, volume, revision })
        });
        services.collect()
    })
}

fn project() -> Project { Project::new(Namespace::new("plan"), "shop") }

fn spec(name: &str, Service { port, volume, revision }: Service) -> io::Result<ContainerSpec> {
    let project = project();
    let binding = |fixed: u16| HashMap::from([("80/tcp".to_owned(), Some(vec![PortBinding { host_ip: None, host_port: Some(fixed.to_string()) }]))]);
    let mount = |named: &str| vec![Mount { typ: Some(MountType::VOLUME), source: Some(project.container_name(named)), target: Some("/data".to_owned()), ..Mount::default() }];
    let host_config = Some(HostConfig { port_bindings: port.map(binding), mounts: volume.map(mount), ..HostConfig::default() });
    let networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project.network().name, EndpointSettings::default())])) });
    let (entrypoint, env) = (Some(vec!["serve".to_owned()]), Some(vec![format!("REVISION={revision}")]));
    let body = ContainerCreateBody { entrypoint, env, host_config, networking_config, ..ContainerCreateBody::default() };
    Ok(ContainerSpec { identity: name.to_owned(), name: project.container_name(name), project, image: IMAGE.parse().map_err(io::Error::other)?, body: body.into(), .. })
}

fn running(spec: &ContainerSpec) -> io::Result<Container> {
    let ports = spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
    let mounted = |volume: &str| json!({ "Type": "volume", "Name": volume, "Source": format!("/var/lib/docker/volumes/{volume}/_data"), "Destination": "/data", "RW": true });
    let endpoints = spec.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten());
    let networks = endpoints
        .map(|(name, endpoint)| (name.clone(), EndpointSettings { network_id: Some("network".to_owned()), ip_address: Some("172.30.0.9".to_owned()), ..endpoint.clone() }))
        .collect::<HashMap<_, _>>();
    let mut labels = spec.labels().map_err(io::Error::other)?;
    labels.insert(spec.project.namespace.key(Label::Inherited), sha256(b"[]").digest().to_owned());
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
    let networks = (!specs.is_empty()).then(|| network("network", &project.network().name)).transpose()?.into_iter().collect();
    Ok(Observation { project, containers, networks, .. })
}

fn network(id: &str, name: &str) -> io::Result<Network> {
    let network = project().network();
    serde_path_to_error::deserialize(json!({ "Id": id, "Name": name, "Labels": network.labels, "Driver": network.driver, "Options": network.options })).map_err(io::Error::other)
}

fn volume(project: &Project, name: &str, folder: &str) -> Result<Volume, Box<dyn Error>> {
    let volume = project.volume(name.to_owned(), "web", Some(directory(Path::new(folder))?));
    let volume = json!({ "Name": volume.name, "Driver": volume.driver, "Mountpoint": "/var/lib/docker", "Labels": volume.labels, "Scope": "local", "Options": volume.driver_opts });
    Ok(serde_path_to_error::deserialize(volume)?)
}

fn container_named(name: &str) -> Resource { Resource::Container(project().container_name(name)) }

fn revised(mut spec: ContainerSpec) -> ContainerSpec {
    spec.body.env = Some(vec!["REVISION=1".to_owned()]);
    spec
}

fn on_a_fixed_port(mut spec: ContainerSpec) -> ContainerSpec {
    spec.body.host_config.get_or_insert_default().port_bindings = Some(publish([PublishedPort::tcp(const { NonZero::new(80).unwrap() }, Ipv4Addr::LOCALHOST.into(), NonZero::new(8001))]));
    spec
}

fn beside_reports(spec: ContainerSpec) -> ContainerSpec {
    let owner = spec.project.name.clone();
    spec.sharing([SharedNetwork { owner, peer: "reports".to_owned() }])
}

fn contents(files: &[(&str, Option<&str>)]) -> Contents { files.iter().map(|&(path, text)| (path.to_owned(), text.map(|text| sha256(text.as_bytes())))).collect::<BTreeMap<_, _>>().into() }

fn edits(changes: impl IntoIterator<Item = Change>) -> Vec<Result<(Option<Vec<String>>, Option<Run>), Difference>> {
    let decided = changes.into_iter().filter_map(|change| match change {
        Change::Keep { files, run, .. } => Some(Ok((files.map(|edit| edit.files.uploads.into_iter().map(|upload| upload.path).collect()), run))),
        Change::Install(members) => members.first().reasons.first().cloned().map(Err),
        _ => None,
    });
    decided.collect()
}

fn with_state(mut current: Observation, contents: Contents, state: State) -> Result<Observation, Box<dyn Error>> {
    current.contents.insert("web".to_owned(), contents);
    current.containers.first_mut().ok_or("missing web container")?.state = state;
    Ok(current)
}

fn provenance(revision: &str) -> Provenance { Provenance { labels: [("revision".to_owned(), revision.to_owned())].into(), variables: [("REVISION".to_owned(), revision.to_owned())].into() } }

fn files(read: &[u8], updated_by_its_owner: &[u8]) -> Vec<Upload> {
    let upload = |path: &str, bytes: &[u8], on_change| Upload { path: path.to_owned(), bytes: bytes.to_vec().into(), on_change, .. };
    vec![upload("/etc/read", read, UploadChange::Recreate), upload("/etc/updated", updated_by_its_owner, UploadChange::Keep)]
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDER]

#[property_test]
fn a_plan_converges_and_no_two_containers_hold_a_port_or_a_volume_at_once(
    #[strategy = services()] before: BTreeMap<&'static str, Service>,
    #[strategy = services()] after: BTreeMap<&'static str, Service>,
    #[strategy = vec(0_u8..4, 16)] pauses: Vec<u8>,
) {
    let specs = |services: &BTreeMap<&str, Service>| services.iter().map(|(name, &service)| spec(name, service)).collect::<io::Result<Vec<_>>>();
    let wanted = specs(&after)?;
    let plan = Plan::new(&wanted, &[], &observed(&specs(&before)?)?, &Policy::default())?;
    let (held, broken, turn) = (RefCell::new(before), RefCell::new(Vec::new()), RefCell::new(pauses.into_iter()));
    let apply = async |change: Change| {
        let pause = turn.borrow_mut().next().unwrap_or_default();
        for _ in 0..pause {
            yield_now().await;
        }
        let resources = change.resources();
        match change {
            Change::Remove(Removal::Container(leaving)) =>
                if held.borrow_mut().remove(leaving.id.as_str()).is_none() {
                    broken.borrow_mut().push(format!("removes {}", leaving.id));
                },
            Change::Install(members) => {
                let names = members.iter().map(|member| member.spec.identity.as_str()).collect::<Vec<_>>();
                let arriving = after.iter().filter(|(name, _)| names.contains(name));
                let mut beside = held.borrow_mut();
                beside.retain(|name, _| !names.contains(name));
                let is_early = |service: &Service| beside.values().any(|other| service.excludes(other));
                broken.borrow_mut().extend(arriving.clone().filter(|(_, service)| is_early(service)).map(|(name, _)| format!("{name} starts beside {beside:?}")));
                beside.extend(arriving);
            }
            _ => (),
        }
        Ok::<_, NEVec<io::Error>>(vec![String::new(); resources.len().get()])
    };
    let progress = Builder::new_current_thread().build()?.block_on(plan.execute(const { NonZero::new(4).unwrap() }, apply));
    prop_assert_eq!((held.into_inner(), broken.into_inner(), progress.withheld), (after, Vec::new(), BTreeMap::new()));
    let again = Plan::new(&wanted, &[], &observed(&wanted)?, &Policy::default())?;
    let changed = again.steps.iter().filter(|step| !matches!(step.change, Change::Keep { update: None, networks: None, run: None, .. })).collect::<Vec<_>>();
    prop_assert_eq!(changed, Vec::<&_>::new(), "a second plan");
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
fn a_version_waits_for_what_its_predecessor_holds(#[case] host: Value, #[case] mounts: Value, #[case] want: Order, #[case(default(json!({})))] endpoint: Value) -> Result<(), Box<dyn Error>> {
    let version = |revision| {
        let plain = spec("web", Service { revision, ..Service::default() })?;
        let endpoints = HashMap::from([(plain.project.network().name, serde_path_to_error::deserialize(endpoint.clone())?)]);
        let (host_config, networking_config) = (Some(serde_path_to_error::deserialize(host.clone())?), Some(NetworkingConfig { endpoints_config: Some(endpoints) }));
        Ok::<_, Box<dyn Error>>(ContainerSpec { body: ContainerCreateBody { host_config, networking_config, ..plain.body.0.clone() }.into(), ..plain })
    };
    let mut held = observed(&[version(0)?])?;
    held.containers.first_mut().ok_or("missing web container")?.inspection.mounts = serde_path_to_error::deserialize(mounts)?;
    let steps = Plan::new(&[version(1)?], &[], &held, &Policy::default())?.steps;
    assert_eq!(steps.iter().flat_map(|step| step.change.members()).map(|member| member.order).collect::<Vec<_>>(), [Some(want)]);
    Ok(())
}

#[rstest]
#[case::a_folder_of_its_own("pages", Order::StartFirst)]
#[case::the_same_folder("orders", Order::StopFirst)]
#[case::a_folder_inside_it("orders/today", Order::StopFirst)]
fn two_versions_run_at_once_in_separate_folders_of_one_volume(#[case] folder: &str, #[case] want: Order) -> Result<(), Box<dyn Error>> {
    let version = |revision, folder: &str| {
        let mut version = spec("web", Service { volume: Some("data"), revision, ..Service::default() })?;
        let mounts = version.body.host_config.iter_mut().flat_map(|host| host.mounts.iter_mut().flatten());
        mounts.for_each(|mount| mount.volume_options = Some(MountVolumeOptions { subpath: Some(folder.to_owned()), ..MountVolumeOptions::default() }));
        Ok::<_, io::Error>(version)
    };
    let steps = Plan::new(&[version(1, folder)?], &[], &observed(&[version(0, "orders")?])?, &Policy::default())?.steps;
    assert_eq!(steps.iter().flat_map(|step| step.change.members()).map(|member| member.order).collect::<Vec<_>>(), [Some(want)]);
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
    let version = |revision| spec("web", Service { port, revision, ..Service::default() }).map(change);
    let decided = match Plan::new(&[version(1)?], &[], &observed(&[version(0)?])?, &Policy::default()) {
        Err(DockerError::Unretainable { name }) => Err(name),
        planned => Ok(planned?.steps.iter().flat_map(|step| step.change.members()).map(|member| member.order).collect::<Vec<_>>()),
    };
    assert_eq!(decided, want.map(|order| vec![Some(order)]).ok_or_else(|| project().container_name("web")));
    Ok(())
}

#[rstest]
#[case::the_first_changes(1, &[Some(Order::StopFirst); 2])]
#[case::the_last_alone_changes(0, &[Some(Order::StartFirst)])]
fn the_last_member_of_a_set_alone_is_replaced_without_an_interruption(#[case] store: u8, #[case] want: &[Option<Order>]) -> Result<(), Box<dyn Error>> {
    let set = |store, web| [("store", store), ("web", web)].into_iter().map(|(name, revision)| spec(name, Service { revision, ..Service::default() })).collect::<io::Result<Vec<_>>>();
    let members = NEVec::try_from_vec(set(store, 1)?).ok_or("a set has members")?;
    let steps = Plan::new(&[], &[members], &observed(&set(0, 0)?)?, &Policy::default())?.steps;
    assert_eq!(steps.iter().flat_map(|step| step.change.members()).map(|member| member.order).collect::<Vec<_>>(), want);
    Ok(())
}

#[rstest]
#[case::a_new_container(|_: ContainerSpec| None, State::Running, Some, Interruption::None)]
#[case::a_version_beside_the_former(Some, State::Running, |spec: ContainerSpec| Some(revised(spec)), Interruption::Connections)]
#[case::a_version_that_needs_its_port(|spec: ContainerSpec| Some(on_a_fixed_port(spec)), State::Running, |spec: ContainerSpec| Some(revised(on_a_fixed_port(spec))), Interruption::Service)]
#[case::a_version_after_one_that_ended(|spec: ContainerSpec| Some(on_a_fixed_port(spec)), State::Exited(FAILED), |spec: ContainerSpec| Some(revised(on_a_fixed_port(spec))), Interruption::None)]
#[case::a_network_that_a_running_container_joins(Some, State::Running, |spec: ContainerSpec| Some(beside_reports(spec)), Interruption::None)]
#[case::a_network_that_a_running_container_leaves(|spec: ContainerSpec| Some(beside_reports(spec)), State::Running, Some, Interruption::Connections)]
#[case::a_container_nobody_declares(Some, State::Running, |_: ContainerSpec| None, Interruption::Service)]
#[case::a_stopped_container_nobody_declares(Some, State::Exited(FAILED), |_: ContainerSpec| None, Interruption::None)]
fn a_plan_says_what_a_change_interrupts(
    #[case] before: fn(ContainerSpec) -> Option<ContainerSpec>,
    #[case] state: State,
    #[case] after: fn(ContainerSpec) -> Option<ContainerSpec>,
    #[case] want: Interruption,
) -> Result<(), Box<dyn Error>> {
    let web = spec("web", Service::default())?;
    let mut current = observed(before(web.clone()).as_slice())?;
    current.containers.iter_mut().filter(|held| held.name == web.name).for_each(|held| held.state = state.clone());
    let steps = Plan::new(after(web).as_slice(), &[], &current, &Policy::default())?.steps;
    let impacts = steps.iter().map(|step| step.change.interruption()).filter(|impact| *impact != Interruption::None).collect::<Vec<_>>();
    assert_eq!(impacts, Some(want).filter(|want| *want != Interruption::None).as_slice(), "{steps:?}");
    Ok(())
}

#[rstest]
#[case::once_a_new_one_is_ready(None, [true, false])]
#[case::before_a_new_one_that_needs_its_port(Some(8001), [false, true])]
fn a_container_nobody_declares_goes(#[case] port: Option<u16>, #[case] want: [bool; 2]) -> Result<(), Box<dyn Error>> {
    let service = |name| spec(name, Service { port, ..Service::default() });
    let steps = Plan::new(&[service("api")?], &[], &observed(&[service("web")?])?, &Policy::default())?.steps;
    let waits = |name: &str, other: &str| steps.iter().any(|step| step.change.resources().contains(&container_named(name)) && step.needs.contains(&container_named(other)));
    assert_eq!([waits("web", "api"), waits("api", "web")], want, "{steps:?}");
    Ok(())
}

// --- [RESOURCES]

#[rstest]
#[case::as_stated(Some("/srv/orders"), "/srv/orders", None)]
#[case::of_another_folder(Some("/srv/orders"), "/srv/pages", Some(ConflictOwner::VolumeSettings(nev!["Options".to_owned()])))]
#[case::of_a_folder_nobody_stated(None, "/srv/pages", None)]
fn a_volume_that_exists_with_other_options_is_refused(#[case] stated: Option<&str>, #[case] held: &str, #[case] want: Option<ConflictOwner>) -> Result<(), Box<dyn Error>> {
    let mut web = spec("web", Service { volume: Some("orders"), ..Service::default() })?;
    let options = MountVolumeOptions { driver_config: stated.map(|path| directory(Path::new(path))).transpose()?, ..MountVolumeOptions::default() };
    web.body.host_config.iter_mut().flat_map(|host| host.mounts.iter_mut().flatten()).for_each(|mount| mount.volume_options = Some(options.clone()));
    let current = Observation { volumes: vec![volume(&project(), &project().container_name("orders"), held)?], ..observed(&[])? };
    let owner = match Plan::new(&[web], &[], &current, &Policy::default()) {
        Err(DockerError::Conflict(conflicts)) => Some(conflicts.first().owner.clone()),
        planned => planned.map(|_| None)?,
    };
    assert_eq!(owner, want);
    Ok(())
}

#[test]
fn a_volume_outlasts_the_session_whose_container_mounts_it_first() -> Result<(), Box<dyn Error>> {
    let session = project().owned_by(Owner { home: "home".to_owned(), session: "shop".to_owned(), engine: "engine".to_owned() });
    let web = ContainerSpec { project: session, ..spec("web", Service { volume: Some("orders"), ..Service::default() })? };
    let steps = Plan::new(&[web], &[], &observed(&[])?, &Policy::default())?.steps;
    let created = steps.into_iter().filter_map(|step| if let Change::CreateVolume(request) = step.change { request.labels } else { None }).collect::<Vec<_>>();
    assert_eq!(created, [project().volume(String::new(), "web", None).labels.unwrap_or_default()]);
    Ok(())
}

#[rstest]
#[case::of_the_project_alone(&["web"], &["plan.shop.web", "plan.shop"])]
#[case::beside_a_stranger(&["web", "stranger"], &["plan.shop.web"])]
fn an_empty_plan_removes_a_network_once_only_its_own_containers_are_on_it(#[case] members: &[&str], #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let network_members = [("network".to_owned(), members.iter().map(|&member| (member.to_owned(), ContainerSummary::default())).collect())].into();
    let current = Observation { network_members, ..observed(&[spec("web", Service::default())?])? };
    let steps = Plan::new(&[], &[], &current, &Policy::default())?.steps;
    let removed = steps.iter().filter(|step| matches!(step.change, Change::Remove(_))).map(|step| step.change.resources().first().name().to_owned()).collect::<Vec<_>>();
    assert_eq!(removed, want);
    Ok(())
}

#[rstest]
#[case::a_running_container_leaves_it(|spec: ContainerSpec| spec, true)]
#[case::the_container_on_it_is_replaced(revised, true)]
#[case::the_former_version_stays_on_it(|spec: ContainerSpec| ContainerSpec { keeps_predecessor: true, ..revised(spec) }, false)]
fn a_network_goes_in_the_plan_in_which_its_last_container_leaves_it(#[case] change: fn(ContainerSpec) -> ContainerSpec, #[case] is_removed: bool) -> Result<(), Box<dyn Error>> {
    let web = spec("web", Service::default())?;
    let name = SharedNetwork { owner: project().name, peer: "reports".to_owned() }.name(&project().namespace);
    let mut current = observed(&[beside_reports(web.clone())])?;
    current.networks.push(network("shared", &name)?);
    let member = ContainerSummary { labels: Some(project().labels()), ..ContainerSummary::default() };
    current.network_members = ["network", "shared"].map(|id| (id.to_owned(), [("web".to_owned(), member.clone())].into())).into();
    let steps = Plan::new(&[change(web)], &[], &current, &Policy::default())?.steps;
    let removals = steps.into_iter().filter(|step| matches!(step.change, Change::Remove(_))).map(|step| (step.change.resources().into_iter().collect::<Vec<_>>(), step.needs));
    assert_eq!(removals.collect::<Vec<_>>(), is_removed.then(|| (vec![Resource::Network(name)], BTreeSet::from([container_named("web")]))).as_slice());
    Ok(())
}

#[rstest]
#[case::its_container_goes_first("shop", false, false, None)]
#[case::a_declared_container_mounts_it("shop", true, false, Some(ConflictOwner::VolumeUser("plan.shop.web".to_owned())))]
#[case::a_container_that_clients_use_mounts_it("shop", false, true, Some(ConflictOwner::VolumeUser("plan.shop.web".to_owned())))]
#[case::it_belongs_to_another_project("reports", false, false, Some(ConflictOwner::Volume))]
fn a_volume_is_removed_after_what_mounts_it_and_only_where_nobody_else_needs_it(
    #[case] owner: &str,
    #[case] is_declared: bool,
    #[case] is_serving: bool,
    #[case] want: Option<ConflictOwner>,
) -> Result<(), Box<dyn Error>> {
    let web = spec("web", Service { volume: Some("orders"), ..Service::default() })?;
    let name = project().container_name("orders");
    let current = Observation { volumes: vec![volume(&Project { name: owner.to_owned(), ..project() }, &name, "/srv/orders")?], ..observed(slice::from_ref(&web))? };
    let policy = Policy { removed_volumes: [name.clone()].into(), serving: is_serving.then(|| "web".to_owned()).into_iter().collect(), .. };
    let planned = match Plan::new(is_declared.then_some(web).as_slice(), &[], &current, &policy) {
        Err(DockerError::Conflict(conflicts)) => Err(conflicts.first().owner.clone()),
        planned => Ok(planned?.steps.into_iter().find(|step| step.change.resources().contains(&Resource::Volume(name.clone()))).map(|step| step.needs)),
    };
    assert_eq!(planned, want.map_or_else(|| Ok(Some(BTreeSet::from([container_named("web")]))), Err));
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
    let plain = ContainerSpec { uploads: files(b"one", b"one"), provenance: provenance("one"), ..spec("web", Service::default())? };
    let steps = Plan::new(&[change(plain.clone())], &[], &observed(&[plain])?, &Policy::default())?.steps;
    let predecessors = steps.into_iter().filter_map(|step| match step.change {
        Change::Install(members) => Some(members.first().predecessor.clone()),
        Change::Keep { update: None, files: None, run: None, .. } => Some(None),
        _ => None,
    });
    assert_eq!(predecessors.collect::<Vec<_>>(), [is_replaced.then(|| "web".to_owned())]);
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
#[case::added_folder(|held: &mut Container| held.inspection.host_config.get_or_insert_default().binds = Some(vec!["/etc:/host:ro".to_owned()]), Difference::Field("HostConfig.Binds".into()))]
#[case::added_privileges(|held: &mut Container| held.inspection.host_config.get_or_insert_default().privileged = Some(true), Difference::Field("HostConfig.Privileged".into()))]
#[case::another_command(|held: &mut Container| held.inspection.config.get_or_insert_default().cmd = Some(vec!["-v".to_owned()]), Difference::Field("Config.Cmd".into()))]
#[case::added_variable(
    |held: &mut Container| held.inspection.config.get_or_insert_default().env.get_or_insert_default().push("EXTRA=manual".to_owned()),
    Difference::Field("Config.Env".into())
)]
fn what_somebody_changed_in_a_container_is_the_reason_to_replace_it(#[case] edit: fn(&mut Container), #[case] reason: Difference) -> Result<(), Box<dyn Error>> {
    let wanted = [spec("web", Service::default())?];
    let mut held = observed(&wanted)?;
    edit(held.containers.first_mut().ok_or("missing web container")?);
    let changes = Plan::new(&wanted, &[], &held, &Policy::default())?.steps.into_iter().map(|step| step.change);
    let reasons = changes.filter_map(|change| if let Change::Install(members) = change { Some(members.first().reasons.clone()) } else { None }).collect::<Vec<_>>();
    assert_eq!(reasons, [[reason]]);
    Ok(())
}

// --- [NETWORKS]

#[rstest]
#[case::to_a_new_one_once_it_moved(&[("web", 7)], &[&["web"][..], &["api"][..]])]
#[case::to_one_that_gives_up_its_own(&[("web", 7), ("api", 8)], &[&["api", "web"][..]])]
fn an_address_goes_from_one_container(#[case] before: &[(&str, u8)], #[case] want: &[&[&str]]) -> Result<(), Box<dyn Error>> {
    let at = |&(name, host): &(&str, u8)| {
        let mut service = spec(name, Service::default())?;
        let reserved = EndpointIpamConfig { ipv4_address: Some(format!("172.30.0.{host}")), ..EndpointIpamConfig::default() };
        let endpoint = EndpointSettings { ipam_config: Some(reserved), ..EndpointSettings::default() };
        service.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(service.project.network().name, endpoint)])) });
        Ok::<_, io::Error>(service)
    };
    let specs = |services: &[(&str, u8)]| services.iter().map(at).collect::<io::Result<Vec<_>>>();
    let steps = Plan::new(&specs(&[("web", 8), ("api", 7)])?, &[], &observed(&specs(before)?)?, &Policy::default())?.steps;
    let changed = steps.iter().map(|step| ["api", "web"].into_iter().filter(|name| step.change.resources().contains(&container_named(name))).collect::<Vec<_>>());
    assert_eq!(changed.filter(|names| !names.is_empty()).collect::<Vec<_>>(), want, "{steps:?}");
    Ok(())
}

#[rstest]
#[case::another_name(json!({ "Aliases": ["web"] }), json!({ "Aliases": ["web", "shop"] }), true)]
#[case::an_address_it_reserves(json!({}), json!({ "IPAMConfig": { "IPv4Address": "172.30.0.7" } }), true)]
#[case::an_address_it_no_longer_reserves(json!({ "IPAMConfig": { "IPv4Address": "172.30.0.7" } }), json!({}), false)]
#[case::a_gateway_priority(json!({}), json!({ "GwPriority": 5 }), true)]
#[case::a_gateway_priority_it_no_longer_states(json!({ "GwPriority": 5 }), json!({}), true)]
#[case::a_driver_option_it_no_longer_states(json!({ "DriverOpts": { "com.docker.network.endpoint.ifname": "shop0" } }), json!({}), true)]
#[case::a_link(json!({}), json!({ "Links": ["cache:store"] }), true)]
fn a_running_container_takes_what_its_endpoint_states(#[case] held: Value, #[case] stated: Value, #[case] is_taken: bool) -> Result<(), Box<dyn Error>> {
    let network = project().network().name;
    let web = |endpoint: &Value| {
        let plain = spec("web", Service::default())?;
        let endpoints = HashMap::from([(network.clone(), serde_path_to_error::deserialize(endpoint.clone())?)]);
        let networking_config = Some(NetworkingConfig { endpoints_config: Some(endpoints) });
        Ok::<_, Box<dyn Error>>(ContainerSpec { body: ContainerCreateBody { networking_config, ..plain.body.0.clone() }.into(), ..plain })
    };
    let steps = Plan::new(&[web(&stated)?], &[], &observed(&[web(&held)?])?, &Policy::default())?.steps;
    let joins = BTreeMap::from([(network.clone(), serde_path_to_error::deserialize(stated)?)]);
    let kept = steps.iter().filter_map(|step| if let Change::Keep { networks, .. } = &step.change { Some(networks.clone()) } else { None }).collect::<Vec<_>>();
    assert_eq!(kept, [is_taken.then(|| Membership { joins, leaves: BTreeSet::new() })], "{steps:?}");
    Ok(())
}

#[rstest]
#[case::the_default_alone(None, &["bridge"], Ok(None))]
#[case::one_it_joined_before(None, &["bridge", "reports"], Ok(Some("reports")))]
#[case::one_in_place_of_the_default(None, &["reports"], Err(Difference::NETWORKS))]
#[case::the_network_of_the_host(Some("host"), &["host"], Ok(None))]
#[case::the_network_of_another_container(Some("container:cache"), &[], Ok(None))]
fn a_container_that_declares_no_network_has_the_one_of_its_mode(#[case] mode: Option<&str>, #[case] attached: &[&str], #[case] want: Result<Option<&str>, Difference>) -> Result<(), Box<dyn Error>> {
    let plain = spec("web", Service::default())?;
    let host_config = Some(HostConfig { network_mode: mode.map(str::to_owned), ..HostConfig::default() });
    let web = ContainerSpec { body: ContainerCreateBody { host_config, networking_config: None, ..plain.body.0.clone() }.into(), ..plain };
    let mut held = observed(slice::from_ref(&web))?;
    let networks = attached.iter().map(|name| ((*name).to_owned(), EndpointSettings::default())).collect();
    held.containers.first_mut().ok_or("missing web container")?.inspection.network_settings.get_or_insert_default().networks = Some(networks);
    let decided = Plan::new(&[web], &[], &held, &Policy::default())?.steps.into_iter().filter_map(|step| match step.change {
        Change::Keep { networks, .. } => Some(Ok(networks.unwrap_or_default().leaves)),
        Change::Install(members) => members.first().reasons.first().cloned().map(Err),
        _ => None,
    });
    assert_eq!(decided.collect::<Vec<_>>(), [want.map(|left| left.map(str::to_owned).into_iter().collect::<BTreeSet<_>>())]);
    Ok(())
}

// --- [READINESS]

#[rstest]
#[case::unknown(None, false, None, Some(Run::Probe))]
#[case::recorded(None, true, None, None)]
#[case::healthy(Some(HealthStatusEnum::HEALTHY), false, None, None)]
#[case::unhealthy(Some(HealthStatusEnum::UNHEALTHY), true, None, Some(Run::Probe))]
#[case::recorded_before_it_started_again(None, true, Some(Duration::from_mins(1)), Some(Run::Probe))]
#[case::recorded_and_running_past_its_startup(None, true, Some(Duration::from_mins(1) + Duration::from_nanos(1)), None)]
fn health_and_recorded_readiness_decide_the_port_probe(
    #[case] status: Option<HealthStatusEnum>,
    #[case] is_recorded: bool,
    #[case] since_restart: Option<Duration>,
    #[case] want: Option<Run>,
) -> Result<(), Box<dyn Error>> {
    let wanted = [ContainerSpec { probe: Probe { port: NonZero::new(80), .. }, ..spec("web", Service::default())? }];
    let (mut held, restarted) = (observed(&wanted)?, Timestamp::constant(1_795_512_600, 0));
    let container = held.containers.first_mut().ok_or("missing web container")?;
    container.inspection.state.get_or_insert_default().health = Some(Health { status, ..Health::default() });
    (container.started, container.finished) = (Some(restarted), since_restart.map(|_| restarted));
    held.time = restarted.checked_add(since_restart.unwrap_or_default())?;
    let policy = Policy { ready: is_recorded.then(|| "web".to_owned()).into_iter().collect(), .. };
    let changes = Plan::new(&wanted, &[], &held, &policy)?.steps.into_iter().map(|step| step.change);
    let runs = changes.filter_map(|change| if let Change::Keep { run, .. } = change { Some(run) } else { None }).collect::<Vec<_>>();
    assert_eq!(runs, [want]);
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::the_one_it_has(&[("/", Some("second"))], State::Running, Ok(None))]
#[case::the_one_before(&[("/", Some("first"))], State::Running, Ok(Some("/app/main")))]
#[case::the_one_before_in_a_stopped_container(&[("/", Some("first"))], State::Exited(FAILED), Err(Difference::Files))]
#[case::the_one_before_in_a_container_that_restarts(&[("/", Some("first"))], State::Restarting(FAILED), Err(Difference::Files))]
#[case::another(&[("/", Some("third"))], State::Running, Err(Difference::Files))]
#[case::an_interrupted_update(&[("/", None)], State::Running, Err(Difference::Files))]
#[case::files_of_the_image_alone(&[], State::Running, Err(Difference::Files))]
fn a_revision_is_updated_in_place_only_from_the_one_before_and_without_a_probe(
    #[case] files: &[(&str, Option<&str>)],
    #[case] state: State,
    #[case] want: Result<Option<&str>, Difference>,
) -> Result<(), Box<dyn Error>> {
    let update = FileUpdate { uploads: vec![Upload { path: "/app/main".to_owned(), bytes: b"second".to_vec().into(), .. }], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let wanted = [ContainerSpec { revision: Some(revision), probe: Probe { port: NonZero::new(80), .. }, ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(files), state)?;
    let decided = edits(Plan::new(&wanted, &[], &current, &Policy::default())?.steps.into_iter().map(|step| step.change));
    let run = want.as_ref().is_ok_and(Option::is_none).then_some(Run::Probe);
    assert_eq!(decided, [want.map(|path| (path.map(|path| vec![path.to_owned()]), run))]);
    Ok(())
}

#[rstest]
#[case::contents_it_has(&[("/etc/key", Some("second")), ("/etc/seen", Some("second"))], State::Running, Ok(None))]
#[case::one_former_file(&[("/etc/key", Some("first")), ("/etc/seen", Some("second"))], State::Running, Ok(Some(&["/etc/key"][..])))]
#[case::an_interrupted_update(&[("/etc/key", None), ("/etc/seen", None)], State::Running, Ok(Some(&["/etc/key", "/etc/seen"][..])))]
#[case::a_paused_container(&[("/etc/key", Some("first"))], State::Paused, Ok(None))]
#[case::a_stopped_container(&[("/etc/key", Some("first"))], State::Exited(FAILED), Err(Difference::Files))]
#[case::a_container_that_restarts(&[("/etc/key", Some("first"))], State::Restarting(FAILED), Err(Difference::Files))]
fn changed_contents_reach_the_container_that_runs(#[case] files: &[(&str, Option<&str>)], #[case] state: State, #[case] want: Result<Option<&[&str]>, Difference>) -> Result<(), Box<dyn Error>> {
    let uploads = [("/etc/key", UploadChange::Reload), ("/etc/seen", UploadChange::Replace)].map(|(path, on_change)| Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), on_change, .. });
    let wanted = [ContainerSpec { uploads: uploads.into(), ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(files), state)?;
    let decided = edits(Plan::new(&wanted, &[], &current, &Policy::default())?.steps.into_iter().map(|step| step.change));
    assert_eq!(decided, [want.map(|paths| (paths.map(|paths| paths.iter().map(|&path| path.to_owned()).collect()), None))]);
    Ok(())
}

#[test]
fn an_edit_and_a_changed_file_meet_in_one_plan() -> Result<(), Box<dyn Error>> {
    let upload = |path: &str, on_change| Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), on_change, .. };
    let update = FileUpdate { uploads: vec![upload("/app/main", UploadChange::Recreate)], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let wanted = [ContainerSpec { revision: Some(revision), uploads: vec![upload("/etc/key", UploadChange::Reload)], ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(&[("/", Some("first")), ("/etc/key", Some("first"))]), State::Running)?;
    let decided = edits(Plan::new(&wanted, &[], &current, &Policy::default())?.steps.into_iter().map(|step| step.change));
    assert_eq!(decided, [Ok((Some(["/app/main", "/etc/key"].map(str::to_owned).into()), None))]);
    Ok(())
}

#[test]
fn a_member_starts_after_the_files_of_the_one_before_it_changed() -> Result<(), Box<dyn Error>> {
    let key = Upload { path: "/etc/key".to_owned(), bytes: b"second".to_vec().into(), on_change: UploadChange::Replace, .. };
    let [store, web] = [ContainerSpec { uploads: vec![key], ..spec("store", Service::default())? }, spec("web", Service::default())?];
    let mut current = observed(slice::from_ref(&store))?;
    current.contents.insert("store".to_owned(), contents(&[("/etc/key", Some("first"))]));
    let plan = Plan::new(&[], &[nev![store.clone(), web.clone()]], &current, &Policy::default())?;
    let step = plan.steps.iter().find(|step| step.change.resources().first().name() == web.name).ok_or("web is not planned")?;
    assert!(step.needs.contains(&Resource::Container(store.name)), "{step:?}");
    Ok(())
}
