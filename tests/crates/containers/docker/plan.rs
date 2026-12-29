use core::{cell::RefCell, error::Error, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{io, path::PathBuf};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, EndpointSettings, Health, HealthStatusEnum, HostConfig, NetworkingConfig, PortBinding};
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use serde_json::json;
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::containers::Revision;
use zirbana_docker::containers::files::{Contents, FileUpdate, Upload, UploadChange};
use zirbana_docker::projects::plan::{Change, Plan, Resource, Run};
use zirbana_docker::{ContainerSpec, Label, Namespace, Project};
use zirbana_docker::{containers::comparison::Difference, containers::health::Probe, projects::Observation};
use zirbana_registry::sha256;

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
    Ok(ContainerSpec { identity: name.to_owned(), name: project.container_name(name), project, image: IMAGE.parse().map_err(io::Error::other)?, body, .. })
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

fn contents(files: &[(&str, Option<&str>)]) -> Contents { files.iter().map(|&(path, text)| (path.to_owned(), text.map(|text| sha256(text.as_bytes())))).collect::<BTreeMap<_, _>>().into() }

fn edits(changes: impl IntoIterator<Item = Change>) -> Vec<Result<(Option<Vec<String>>, Option<Run>), Difference>> {
    let decided = changes.into_iter().filter_map(|change| match change {
        Change::Keep { files, run, .. } => Some(Ok((files.map(|edit| edit.files.uploads.into_iter().map(|upload| upload.path).collect()), run))),
        Change::Install(members) => members.first().reasons.first().cloned().map(Err),
        _ => None,
    });
    decided.collect()
}

fn with_state(mut current: Observation, contents: Contents, status: ContainerStateStatusEnum) -> Result<Observation, Box<dyn Error>> {
    current.contents.insert("web".to_owned(), contents);
    let state = current.containers.first_mut().ok_or("missing web container")?.state.get_or_insert_default();
    (state.running, state.status) = (Some(status != ContainerStateStatusEnum::EXITED), Some(status));
    (state.restarting, state.paused) = (Some(status == ContainerStateStatusEnum::RESTARTING), Some(status == ContainerStateStatusEnum::PAUSED));
    Ok(current)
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
    let changed = again.steps.iter().filter(|step| !matches!(step.change, Change::Keep { update: None, networks: None, run: None, .. })).collect::<Vec<_>>();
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

#[rstest]
#[case::the_one_it_has(&[("/", Some("second"))], ContainerStateStatusEnum::RUNNING, Ok(None))]
#[case::the_one_before(&[("/", Some("first"))], ContainerStateStatusEnum::RUNNING, Ok(Some("/app/main")))]
#[case::the_one_before_in_a_stopped_container(&[("/", Some("first"))], ContainerStateStatusEnum::EXITED, Err(Difference::Files))]
#[case::the_one_before_in_a_container_that_restarts(&[("/", Some("first"))], ContainerStateStatusEnum::RESTARTING, Err(Difference::Files))]
#[case::another(&[("/", Some("third"))], ContainerStateStatusEnum::RUNNING, Err(Difference::Files))]
#[case::an_interrupted_update(&[("/", None)], ContainerStateStatusEnum::RUNNING, Err(Difference::Files))]
#[case::files_of_the_image_alone(&[], ContainerStateStatusEnum::RUNNING, Err(Difference::Files))]
fn a_revision_is_updated_in_place_only_from_the_one_before_and_without_a_probe(
    #[case] files: &[(&str, Option<&str>)],
    #[case] status: ContainerStateStatusEnum,
    #[case] want: Result<Option<&str>, Difference>,
) -> Result<(), Box<dyn Error>> {
    let update = FileUpdate { uploads: vec![Upload { path: "/app/main".to_owned(), bytes: b"second".to_vec().into(), .. }], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let wanted = [ContainerSpec { revision: Some(revision), probe: Probe { port: NonZero::new(80), .. }, ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(files), status)?;
    let decided = edits(Plan::new(&project(), &wanted, &[], &current)?.steps.into_iter().map(|step| step.change));
    let run = want.as_ref().is_ok_and(Option::is_none).then_some(Run::Probe);
    assert_eq!(decided, [want.map(|path| (path.map(|path| vec![path.to_owned()]), run))]);
    Ok(())
}

#[rstest]
#[case::contents_it_has(&[("/etc/key", Some("second")), ("/etc/seen", Some("second"))], ContainerStateStatusEnum::RUNNING, Ok(None))]
#[case::one_former_file(&[("/etc/key", Some("first")), ("/etc/seen", Some("second"))], ContainerStateStatusEnum::RUNNING, Ok(Some(&["/etc/key"][..])))]
#[case::an_interrupted_update(&[("/etc/key", None), ("/etc/seen", None)], ContainerStateStatusEnum::RUNNING, Ok(Some(&["/etc/key", "/etc/seen"][..])))]
#[case::a_paused_container(&[("/etc/key", Some("first"))], ContainerStateStatusEnum::PAUSED, Ok(None))]
#[case::a_stopped_container(&[("/etc/key", Some("first"))], ContainerStateStatusEnum::EXITED, Err(Difference::Files))]
#[case::a_container_that_restarts(&[("/etc/key", Some("first"))], ContainerStateStatusEnum::RESTARTING, Err(Difference::Files))]
fn changed_contents_reach_the_container_that_runs(
    #[case] files: &[(&str, Option<&str>)],
    #[case] status: ContainerStateStatusEnum,
    #[case] want: Result<Option<&[&str]>, Difference>,
) -> Result<(), Box<dyn Error>> {
    let uploads = [("/etc/key", UploadChange::Reload), ("/etc/seen", UploadChange::Replace)].map(|(path, on_change)| Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), on_change, .. });
    let wanted = [ContainerSpec { uploads: uploads.into(), ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(files), status)?;
    let decided = edits(Plan::new(&project(), &wanted, &[], &current)?.steps.into_iter().map(|step| step.change));
    assert_eq!(decided, [want.map(|paths| (paths.map(|paths| paths.iter().map(|&path| path.to_owned()).collect()), None))]);
    Ok(())
}

#[test]
fn an_edit_and_a_changed_file_meet_in_one_plan() -> Result<(), Box<dyn Error>> {
    let upload = |path: &str, on_change| Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), on_change, .. };
    let update = FileUpdate { uploads: vec![upload("/app/main", UploadChange::Recreate)], .. };
    let revision = Revision { digest: sha256(b"second"), archive: PathBuf::new(), update: Some((sha256(b"first"), update)) };
    let wanted = [ContainerSpec { revision: Some(revision), uploads: vec![upload("/etc/key", UploadChange::Reload)], ..spec("web", Service::default())? }];
    let current = with_state(observed(&wanted)?, contents(&[("/", Some("first")), ("/etc/key", Some("first"))]), ContainerStateStatusEnum::RUNNING)?;
    let decided = edits(Plan::new(&project(), &wanted, &[], &current)?.steps.into_iter().map(|step| step.change));
    assert_eq!(decided, [Ok((Some(["/app/main", "/etc/key"].map(str::to_owned).into()), None))]);
    Ok(())
}

#[test]
fn a_member_starts_after_the_files_of_the_one_before_it_changed() -> Result<(), Box<dyn Error>> {
    let key = Upload { path: "/etc/key".to_owned(), bytes: b"second".to_vec().into(), on_change: UploadChange::Replace, .. };
    let [store, web] = [ContainerSpec { uploads: vec![key], ..spec("store", Service::default())? }, spec("web", Service::default())?];
    let mut current = observed(slice::from_ref(&store))?;
    current.contents.insert("store".to_owned(), contents(&[("/etc/key", Some("first"))]));
    let plan = Plan::new(&project(), &[], &[nev![store.clone(), web.clone()]], &current)?;
    let step = plan.steps.iter().find(|step| step.change.resources().first().name() == web.name).ok_or("web is not planned")?;
    assert!(step.needs.contains(&Resource::Container(store.name)), "{step:?}");
    Ok(())
}
