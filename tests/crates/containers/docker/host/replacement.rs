use core::cell::{Cell, RefCell};
use core::{assert_matches, net::Ipv4Addr, num::NonZero, pin::pin, slice::from_ref, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use bollard::models::{Mount, MountType};
use futures::future::{OptionFuture, join_all};
use futures::{Stream, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, sleep, timeout};
use zirbana_docker::containers::Container;
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_docker::projects::plan::{Plan, Policy};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ConflictOwner, ContainerSpec, Docker, DockerError, Host, NotReady, Project};
use zirbana_docker::{containers::exec::Limits, containers::files::Upload, containers::health::Probe};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Failpoint, Fault, Pause, wire};

use super::{BOUND, ENDING, ORDERS, Outcome, PORT, STORED, at_each_write, changes, check, cut, echoed, echoing, engine, orders, port, project, refusal, run_program, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const WEB: &[&str] = &["web"];
const WEB_AND_STORE: &[&str] = &["web", "store"];
const STORE: &[&str] = &["store"];
const REVISION: &str = "/settings/revision";
const SCRATCH: &str = "/scratch/orders";
const WRITTEN: &str = "/settings/written";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    service: Option<&'static str>,
    revision: String,
    answers: bool,
}

impl Version {
    fn new(service: Option<&'static str>, revision: &str, answers: bool) -> Self { Self { service, revision: revision.to_owned(), answers } }
}

struct Deployment {
    engine: Docker,
    project: Project,
    home: TempDir,
    names: &'static [&'static str],
    revisions: Cell<u32> = Cell::new(0),
    drain: Duration = Duration::ZERO,
    keeps_predecessor: bool = false,
    auto_remove: bool = false,
    publishes: bool = false,
}

impl Deployment {
    fn new(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { engine: engine()?, project: project("replacement")?, home: TempDir::new_in("/tmp")?, names, .. }) }

    fn next_revision(&self) -> String {
        self.revisions.update(|revision| revision + 1);
        format!("revision-{}", self.revisions.get())
    }

    fn spec(&self, name: &str, revision: &str) -> Outcome<ContainerSpec> {
        let data = (name == "store").then(|| json!({ "Type": "volume", "Source": self.project.container_name("data"), "Target": "/data" }));
        let scratch = self.auto_remove.then(|| json!({ "Type": "volume", "Target": "/scratch/" }));
        let body = json!({
            "Env": [format!("REVISION={revision}")],
            "NetworkingConfig": { "EndpointsConfig": { (self.project.network().name): { "Aliases": [name] } } },
            "HostConfig": {
                "Mounts": data.into_iter().chain(scratch).collect::<Vec<_>>(),
                "PortBindings": if self.publishes { json!({ "80/tcp": [{ "HostIp": "127.0.0.1" }] }) } else { json!({}) },
                "AutoRemove": self.auto_remove,
                "RestartPolicy": { "Name": if self.auto_remove { "no" } else { "unless-stopped" } }
            }
        });
        let probe = Probe { check: Some(check(&format!("nc -z 127.0.0.1 {PORT}"))), within: ENDING, .. };
        let uploads = self.auto_remove.then(|| Upload { path: REVISION.to_owned(), bytes: revision.as_bytes().to_vec().into(), .. }).into_iter().collect();
        Ok(ContainerSpec { probe, uploads, drain: self.drain, keeps_predecessor: self.keeps_predecessor, ..with_settings(echoing(&self.project, name), body)? })
    }

    fn specs(&self, revision: &str) -> Outcome<Vec<ContainerSpec>> { self.names.iter().map(|name| self.spec(name, revision)).collect() }

    async fn apply(&self, docker: &Docker, specs: &[ContainerSpec], serving: BTreeSet<String>) -> Result<(), NEVec<DockerError>> {
        let observed = docker.observe_project(&self.project, BOUND).await?;
        docker.apply_plan(Plan::new(&[], NEVec::try_from_slice(specs).as_slice(), &observed, &Policy { serving, .. })?, BOUND).await.map(drop)
    }

    async fn converge(&self, docker: &Docker, revision: &str) -> Outcome<()> { Box::pin(self.apply(docker, &self.specs(revision)?, BTreeSet::new())).await.map_err(shown) }

    async fn recover(&self) -> Outcome<()> { self.engine.recover_replacements(&self.project, |_| true).await.map_err(shown) }

    async fn containers(&self) -> Outcome<Vec<Container>> { Ok(self.engine.observe_project(&self.project, BOUND).await.map_err(shown)?.containers) }

    async fn held(&self) -> Outcome<Vec<Version>> {
        let network = self.project.network().name;
        let service = |held: &Container| self.names.iter().copied().find(|name| held.name == self.project.container_name(name));
        let answers = |held: &Container| {
            let aliases = held.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.aliases.as_deref());
            held.is_running() && aliases.into_iter().flatten().any(|alias| self.names.contains(&alias.as_str()))
        };
        Ok(self.containers().await?.iter().map(|held| Version::new(service(held), revision(held), answers(held))).sorted().collect())
    }

    fn serving(&self, revision: &str, aside: &[(&str, bool)]) -> Vec<Version> {
        let aside = aside.iter().map(|&(earlier, answers)| Version::new(None, earlier, answers));
        aside.chain(self.names.iter().map(|&name| Version::new(Some(name), revision, true))).sorted().collect()
    }

    async fn successor(&self, starts: &mut (impl Stream<Item = Result<(String, String), bollard::errors::Error>> + Unpin)) -> Outcome<Container> {
        loop {
            let (_, started) = starts.try_next().await?.ok_or("Docker ended its events")?;
            if let Some(held) = self.engine.container(&started).await?.filter(|held| revision(held) == "second") {
                break Ok(held);
            }
        }
    }

    async fn interrupted<T>(&self, point: &Arc<Failpoint>, work: impl AsyncFnOnce(&Docker) -> T) -> Outcome<(Option<T>, Vec<Version>)> {
        let (docker, _wire) = cut(self.home.path(), point)?;
        let ended = run_program(point, work(&docker)).await?;
        OptionFuture::from((!point.is_crash()).then(|| docker.finished())).await;
        let left = self.held().await?;
        assert!(self.names != WEB || left.iter().any(|version| version.answers), "nothing serves after {point}: {left:?}");
        Ok((ended, left))
    }

    async fn converge_without_writes(&self, revision: &str) -> Outcome<()> {
        let point = Fault::LostRequest.at(0);
        let (docker, _wire) = cut(self.home.path(), &point)?;
        match (self.converge(&docker, revision).await, point.calls()) {
            (Ok(()), 0) => Ok(()),
            (ended, writes) => Err(format!("a repeated run of {revision} sends {writes} writes and ends with {ended:?}").into()),
        }
    }

    async fn install_pair(&self) -> Outcome<[String; 2]> {
        let web = async || Outcome::Ok(self.engine.container(&self.project.container_name("web")).await?.map(|held| held.id).ok_or("nothing is named web")?);
        self.converge(&self.engine, "first").await?;
        let first = web().await?;
        self.converge(&self.engine, "second").await?;
        Ok([first, web().await?])
    }

    // --- [FILES]

    fn stored(&self) -> Vec<&'static str> {
        let paths = [(STORED, self.names.contains(&"store")), (SCRATCH, self.auto_remove)];
        paths.into_iter().filter_map(|(path, is_mounted)| is_mounted.then_some(path)).collect()
    }

    fn written(&self) -> Vec<&'static str> { self.stored().into_iter().chain(self.auto_remove.then_some(WRITTEN)).collect() }

    async fn write(&self) -> Outcome<()> {
        let uploads = self.written().into_iter().map(|path| Upload { path: path.to_owned(), ..orders() }).collect::<Vec<_>>();
        Ok(self.engine.upload(&self.project.container_name("store"), &uploads).await?)
    }

    async fn lost(&self, paths: Vec<&'static str>) -> Outcome<Vec<&'static str>> {
        let store = self.project.container_name("store");
        let reading = join_all(paths.iter().map(|path| self.engine.read_file(&self.project.namespace, &store, path, Limits { .. }))).await;
        let read = reading.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(paths.into_iter().zip(read).filter(|(_, held)| held.as_deref() != Some(ORDERS)).map(|(path, _)| path).collect())
    }
}

async fn over_deployments(fault: Fault, deploy: impl Fn() -> Outcome<Deployment>, trial: impl AsyncFn(&Deployment, &Arc<Failpoint>, [&str; 2]) -> Outcome<Option<String>>) -> Outcome<()> {
    let idle = RefCell::new(Vec::new());
    at_each_write(fault, async |point: &Arc<Failpoint>| {
        let held = idle.borrow_mut().pop();
        let (deployment, former) = match held {
            Some(held) => held,
            None => {
                let deployment = deploy()?;
                let first = deployment.next_revision();
                deployment.converge(&deployment.engine, &first).await?;
                (deployment, first)
            }
        };
        deployment.write().await?;
        let serving = Box::pin(trial(&deployment, point, [&former, &deployment.next_revision()])).await?;
        idle.borrow_mut().extend(serving.map(|serving| (deployment, serving)));
        Ok(())
    })
    .await
}

fn never_ready() -> Probe { Probe { check: Some(check("false")), within: Duration::from_millis(500), .. } }

fn revision(held: &Container) -> &str {
    let environment = held.inspection.config.as_ref().and_then(|config| config.env.as_deref()).unwrap_or_default();
    environment.iter().find_map(|entry| entry.strip_prefix("REVISION=")).unwrap_or_default()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[rstest]
#[case::killed(WEB, false, Fault::CrashAfter, false)]
#[case::killed_in_turn(WEB_AND_STORE, false, Fault::CrashAfter, true)]
#[case::killed_beside_a_copy_of_what_removes_itself(STORE, true, Fault::CrashAfter, true)]
#[case::with_a_lost_reply(WEB_AND_STORE, false, Fault::LostReply, false)]
#[tokio::test]
async fn the_next_run_finishes_a_replacement_interrupted_at_any_write(#[case] names: &'static [&'static str], #[case] auto_remove: bool, #[case] fault: Fault, #[case] recovers: bool) -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        let (ended, left) = trial.interrupted(point, async |docker: &Docker| trial.converge(docker, next).await).await?;
        if !point.is_reached() {
            ended.ok_or("the run was killed")??;
            assert_eq!(left, trial.serving(next, &[]), "a run that nobody interrupted");
        }
        if recovers {
            trial.recover().await?;
            let recovered = trial.held().await?;
            assert!([former, next].map(|version| trial.serving(version, &[])).contains(&recovered), "recovery after {point} turned {left:?} into {recovered:?}");
        }
        trial.converge(&trial.engine, next).await.map_err(|failure| format!("the next run after {left:?}: {failure}"))?;
        assert_eq!(trial.held().await?, trial.serving(next, &[]), "the next run after {point} left {left:?}");
        assert_eq!(trial.lost(trial.stored()).await?, [""; 0], "volumes without their orders after {point}");
        trial.converge_without_writes(next).await?;
        Ok((!auto_remove).then(|| next.to_owned()))
    };
    over_deployments(fault, || Ok(Deployment { auto_remove, ..Deployment::new(names)? }), trial).await
}

#[rstest]
#[case::beside(WEB, false, Fault::CrashAfter)]
#[case::in_turn(WEB_AND_STORE, false, Fault::CrashAfter)]
#[case::beside_a_copy_of_what_removes_itself(STORE, true, Fault::CrashAfter)]
#[case::beside_a_copy_and_with_a_lost_reply(STORE, true, Fault::LostReply)]
#[tokio::test]
async fn a_failed_replacement_returns_to_the_earlier_versions_also_when_interrupted_at_any_write(
    #[case] names: &'static [&'static str],
    #[case] auto_remove: bool,
    #[case] fault: Fault,
) -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        let mut specs = trial.specs(next)?;
        let last = specs.last_mut().ok_or("a trial has a container")?;
        last.probe = never_ready();
        let unready = last.name.clone();
        let (ended, left) = trial.interrupted(point, async |docker: &Docker| trial.apply(docker, &specs, BTreeSet::new()).await).await?;
        trial.recover().await?;
        assert_eq!(trial.held().await?, trial.serving(former, &[]), "recovery after {point} from {left:?}");
        assert_eq!(trial.lost(trial.written()).await?, [""; 0], "files the earlier version lost after {point}");
        trial.converge_without_writes(former).await?;
        if point.is_reached() {
            return Ok((!auto_remove).then(|| former.to_owned()));
        }

        assert_eq!(left, trial.serving(former, &[]), "a run that nobody interrupted");
        let repeated = trial.apply(&trial.engine, &specs, BTreeSet::new()).await;
        for refused in [ended.ok_or("the run was killed")?, repeated] {
            assert_matches!(refusal(refused)?, DockerError::NotReady { name, .. } if name == unready);
        }
        assert_eq!(trial.held().await?, trial.serving(former, &[]), "a second failure in place of one that was undone");
        assert_eq!(trial.lost(trial.written()).await?, [""; 0], "files the earlier version lost in its second return");
        trial.converge(&trial.engine, next).await?;
        assert_eq!(trial.held().await?, trial.serving(next, &[]), "a version that is ready, after two that were not");
        Ok((!auto_remove).then(|| next.to_owned()))
    };
    over_deployments(fault, || Ok(Deployment { auto_remove, ..Deployment::new(names)? }), trial).await
}

#[rstest]
#[case::by_the_next_run(WEB, false)]
#[case::by_a_recovery(WEB_AND_STORE, true)]
#[tokio::test]
async fn an_installed_successor_that_ended_before_its_handover_gives_way(#[case] names: &'static [&'static str], #[case] recovers: bool) -> Outcome<()> {
    let trial = Deployment::new(names)?;
    trial.converge(&trial.engine, "first").await?;
    let (point, socket, installed) = (Fault::CrashAfter.at(0), trial.home.path().join("engine"), format!("name={}", trial.project.container_name("web")));
    let _wire = wire::http(&socket, engine_socket()?, &point, move |_, uri| uri.path().ends_with("/rename") && uri.query() == Some(installed.as_str()))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    assert!(run_program(&point, trial.converge(&docker, "second")).await?.is_none(), "the run ended before its successor got its name");
    for held in trial.containers().await?.iter().filter(|held| revision(held) == "second") {
        trial.engine.stop(&held.id).await?;
    }
    let serving = if recovers {
        trial.recover().await?;
        "first"
    } else {
        trial.converge(&trial.engine, "second").await?;
        "second"
    };
    assert_eq!(trial.held().await?, trial.serving(serving, &[]));
    Ok(())
}

#[tokio::test]
async fn rollback_restores_the_bind_mount_at_the_failed_upload_path() -> Outcome<()> {
    let trial = Deployment { auto_remove: true, ..Deployment::new(STORE)? };
    let source = trial.home.path().join("revision");
    fs_err::write(&source, "stated")?;
    let mount = Mount { typ: Some(MountType::BIND), source: source.to_str().map(str::to_owned), target: Some(REVISION.to_owned()), ..Mount::default() };
    let mut first = ContainerSpec { uploads: Vec::new(), ..trial.spec("store", "first")? };
    first.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
    let second = ContainerSpec { probe: never_ready(), ..trial.spec("store", "second")? };
    trial.apply(&trial.engine, &[first], BTreeSet::new()).await.map_err(shown)?;
    assert_matches!(refusal(trial.apply(&trial.engine, &[second], BTreeSet::new()).await)?, DockerError::NotReady { .. });
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    assert_eq!(fs_err::read_to_string(&source)?, "stated");
    Ok(())
}

// --- [STARTUP]

#[tokio::test]
async fn a_successor_survives_its_predecessor_exiting_during_startup() -> Outcome<()> {
    let trial = Deployment { auto_remove: true, ..Deployment::new(WEB)? };
    trial.converge(&trial.engine, "first").await?;
    let web = trial.project.container_name("web");
    let mut candidate = trial.spec("web", "second")?;
    candidate.probe.check = Some(check("test -e /tmp/ready"));
    let mut starts = pin!(changes(&trial.engine, &trial.project, &["start"]));
    let ending = async {
        let successor = trial.successor(&mut starts).await?;
        trial.engine.stop(&web).await?;
        Outcome::Ok(trial.engine.output(&successor.id, shell("touch /tmp/ready")).await?)
    };
    let ended = tokio::join!(trial.apply(&trial.engine, from_ref(&candidate), BTreeSet::new()), timeout(ENDING, ending));
    assert_matches!(ended, (Ok(()), Ok(Ok(_))), "the replacement, and the end of its predecessor");
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[rstest]
#[case::beside(WEB)]
#[case::in_turn(STORE)]
#[tokio::test]
async fn a_replacement_dropped_before_its_successor_is_ready_goes_back_in_the_background(#[case] names: &'static [&'static str]) -> Outcome<()> {
    let trial = Deployment::new(names)?;
    trial.converge(&trial.engine, "first").await?;
    let unready = trial.specs("second")?.into_iter().map(|spec| ContainerSpec { probe: Probe { check: Some(check("false")), within: 2 * ENDING, .. }, ..spec }).collect::<Vec<_>>();
    let mut starts = pin!(changes(&trial.engine, &trial.project, &["start"]));
    tokio::select! {
        replaced = trial.apply(&trial.engine, &unready, BTreeSet::new()) => return Err(format!("the replacement ended first: {replaced:?}").into()),
        started = trial.successor(&mut starts) => drop(started?),
    }
    timeout(ENDING, trial.engine.finished()).await?;
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    Ok(())
}

#[tokio::test]
async fn a_successor_starts_once_even_when_its_address_changes() -> Outcome<()> {
    let trial = Deployment::new(WEB)?;
    let gate = trial.home.path().join("gate");
    let opened = gate.join("open");
    fs_err::create_dir(&gate)?;
    fs_err::write(&opened, "")?;
    let once = |revision: &str| {
        let mut spec = trial.spec("web", revision)?;
        spec.body.entrypoint = Some(["sh", "-c", &format!("mkdir /tmp/once && exec nc -lk -p {PORT} -e cat")].map(str::to_owned).into());
        spec.probe.check = Some(check("test -e /gate/open"));
        let mount = Mount { typ: Some(MountType::BIND), source: gate.to_str().map(str::to_owned), target: Some("/gate".to_owned()), read_only: Some(true), ..Mount::default() };
        spec.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
        Outcome::Ok(spec)
    };
    let network = trial.project.network().name;
    let address = |held: &Container| held.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.ip_address.clone());
    let joining = json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } } });
    let neighbor = trial.engine.converge(&with_settings(echoing(&trial.project, "neighbor"), joining)?).await.map_err(shown)?;
    trial.engine.converge(&once("first")?).await.map_err(shown)?;
    fs_err::remove_file(&opened)?;
    let second = once("second")?;
    let mut starts = pin!(changes(&trial.engine, &trial.project, &["start"]));
    let leaving = async {
        let started = trial.successor(&mut starts).await?;
        trial.engine.stop_and_remove(&neighbor).await?;
        fs_err::write(&opened, "")?;
        Outcome::Ok(started)
    };
    let (serving, started) = match tokio::join!(trial.engine.converge(&second), timeout(ENDING, leaving)) {
        (Ok(serving), Ok(Ok(started))) => (serving, started),
        ended => return Err(format!("the replacement, and its neighbor's end: {ended:?}").into()),
    };
    let now = trial.engine.container(&serving).await?.ok_or("the successor is gone")?;
    assert_eq!(now.id, started.id, "the container that started is the one that serves");
    assert_ne!(address(&now), address(&started), "it took the address its lower neighbor left");
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[tokio::test]
async fn a_plan_made_before_its_containers_went_away_replaces_one_and_keeps_the_other_removed() -> Outcome<()> {
    let trial = Deployment::new(WEB_AND_STORE)?;
    trial.converge(&trial.engine, "first").await?;
    let observed = trial.engine.observe_project(&trial.project, BOUND).await.map_err(shown)?;
    let plan = Plan::new(&[trial.spec("web", "second")?], &[], &observed, &Policy::default())?;
    for held in &observed.containers {
        trial.engine.remove(&held.id).await?;
    }
    trial.engine.apply_plan(plan, BOUND).await.map_err(shown)?;
    assert_eq!(trial.held().await?, [Version::new(Some("web"), "second", true)]);
    Ok(())
}

// --- [HANDOVER]

#[tokio::test]
async fn a_successor_that_exits_before_automatic_restart_keeps_its_predecessor_serving() -> Outcome<()> {
    let trial = Deployment::new(WEB)?;
    trial.converge(&trial.engine, "first").await?;
    let (enabling, socket) = (Pause::before(0), trial.home.path().join("engine"));
    let _wire = wire::http(&socket, engine_socket()?, &enabling.point, |_, uri| uri.path().ends_with("/update"))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let next = trial.spec("web", "second")?;
    let mut replacing = pin!(docker.converge(&next));
    let enabling = timeout(ENDING, enabling.during(&mut replacing)).await??;
    let containers = trial.containers().await?;
    let successor = containers.iter().find(|held| revision(held) == "second").ok_or("missing successor")?;
    let id = &successor.id;
    trial.engine.kill(id).await?;
    let exit = timeout(ENDING, trial.engine.wait_exit(id, None)).await??;
    enabling.resume();
    assert_matches!(refusal(replacing.await)?, DockerError::NotReady { reason: NotReady::Exited { exit: Some(ended), .. }, .. } if ended == exit);
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    Ok(())
}

#[tokio::test]
async fn a_version_that_has_to_stop_first_serves_on_when_its_caller_refuses() -> Outcome<()> {
    let trial = Deployment::new(STORE)?;
    trial.converge(&trial.engine, "first").await?;
    let plan = async || {
        let observed = trial.engine.observe_project(&trial.project, BOUND).await.map_err(shown)?;
        Outcome::Ok(Plan::new(&trial.specs("second")?, &[], &observed, &Policy::default())?)
    };
    let asked = RefCell::new(Vec::new());
    let refuse = async |leaving: &[Container]| {
        asked.borrow_mut().extend(leaving.iter().map(|container| (container.name.clone(), container.is_running())));
        Err(DockerError::OwnerTimeout)
    };
    let refused = trial.engine.advance_plan(plan().await?, BOUND, refuse).await;
    assert_matches!(refused.failed.as_slice(), [(_, DockerError::OwnerTimeout)]);
    assert_eq!(asked.take(), [(trial.project.container_name("store"), true)], "the closure sees the version that serves");
    assert_eq!(trial.held().await?, trial.serving("first", &[]), "nothing is left of the version that was refused");

    let admitted = trial.engine.advance_plan(plan().await?, BOUND, async |_: &[Container]| Ok::<_, DockerError>(())).await;
    assert_matches!(admitted.failed.as_slice(), []);
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[tokio::test]
async fn a_container_nobody_declares_is_announced_and_lets_its_clients_finish() -> Outcome<()> {
    let trial = Deployment { drain: 20 * ENDING, publishes: true, ..Deployment::new(WEB)? };
    trial.converge(&trial.engine, "first").await?;
    let web = trial.project.container_name("web");
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&trial.engine, &web).await?)).await?;
    echoed(&mut client).await?;
    let observed = trial.engine.observe_project(&trial.project, BOUND).await.map_err(shown)?;
    let (client, using) = (RefCell::new(Some(client)), RefCell::new(None));
    let announced = async |leaving: &[Container]| {
        assert_matches!(leaving, [container] if container.name == web && container.is_running());
        let mut client = client.take().ok_or_else(|| DockerError::missing(&web))?;
        let late = tokio::spawn(async move {
            sleep(Duration::from_secs(2)).await;
            echoed(&mut client).await
        });
        using.replace(Some(late));
        Ok::<_, DockerError>(())
    };
    let started = Instant::now();
    let removed = timeout(4 * ENDING, trial.engine.advance_plan(Plan::new(&[], &[], &observed, &Policy::default())?, BOUND, announced)).await?;
    assert_matches!(removed.failed.as_slice(), []);
    using.take().ok_or("nobody announced the container")?.await?.map_err(|cut| format!("its client got no answer after the announcement: {cut}"))?;
    assert!(started.elapsed() >= Duration::from_secs(2), "the container left its client after {:?}", started.elapsed());
    assert_eq!(trial.held().await?, []);
    Ok(())
}

#[tokio::test]
async fn a_new_deployment_waits_for_a_cancelled_replacement() -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        let (docker, _wire) = cut(trial.home.path(), point)?;
        let ended = run_program(point, trial.converge(&docker, next)).await?;
        let (observed, replaced) = tokio::join!(docker.observe_project(&trial.project, BOUND), docker.replacements(&trial.project));
        assert_eq!(observed.map_err(shown)?.replacing(), BTreeSet::new(), "the next plan saw a replacement under way after {point}");
        assert_eq!(replaced?, BTreeSet::new(), "the next recovery saw a replacement under way after {point}");
        let left = trial.held().await?;
        let whole = match ended {
            Some(ended) => ended.map(|()| vec![next])?,
            None => vec![former, next],
        };
        assert!(whole.iter().any(|version| left == trial.serving(version, &[])), "one of {whole:?} was expected after {point}: {left:?}");
        let last = trial.next_revision();
        trial.converge(&docker, &last).await.map_err(|failure| format!("the next run: {failure}"))?;
        assert_eq!(trial.held().await?, trial.serving(&last, &[]), "the next run after {point}");
        Ok(Some(last))
    };
    over_deployments(Fault::Cancellation, || Deployment::new(WEB_AND_STORE), trial).await
}

#[rstest]
#[case::rolled_back(WEB, Handover::RollBack, false)]
#[case::rolled_back_in_turn_by_a_recovery(WEB_AND_STORE, Handover::RollBack, true)]
#[case::completed(WEB, Handover::Complete, false)]
#[tokio::test]
async fn a_handover_interrupted_at_any_write_goes_on(#[case] names: &'static [&'static str], #[case] handover: Handover, #[case] recovers: bool) -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        trial.converge(&trial.engine, next).await?;
        let installed = trial.engine.container(&trial.project.container_name("web")).await?.map(|held| held.id).ok_or("nothing is named web")?;
        let serving = if handover == Handover::RollBack { former } else { next };
        let (settled, left) = trial.interrupted(point, async |docker: &Docker| docker.settle(&trial.project, &installed, handover).await).await?;
        if let Some(settled) = settled {
            settled.map_err(shown)?;
            assert_eq!(left, trial.serving(serving, &[]), "{handover:?} that nobody interrupted");
        }
        if recovers {
            trial.recover().await?;
        } else {
            trial.engine.settle(&trial.project, &installed, handover).await.map_err(shown)?;
        }
        assert_eq!(trial.held().await?, trial.serving(serving, &[]), "{handover:?} after {point} left {left:?}");
        Ok(Some(serving.to_owned()))
    };
    over_deployments(Fault::CrashAfter, || Ok(Deployment { keeps_predecessor: true, ..Deployment::new(names)? }), trial).await
}

#[tokio::test]
async fn a_port_nobody_chose_stays_with_its_container_over_a_restart() -> Outcome<()> {
    let trial = Deployment { publishes: true, ..Deployment::new(WEB)? };
    let spec = trial.spec("web", "first")?;
    let id = trial.engine.converge(&spec).await.map_err(shown)?;
    let assigned = port(&trial.engine, &id).await?;
    trial.engine.stop(&id).await?;
    assert!(trial.engine.occupied_ports().await?.iter().any(|port| port.get() == assigned), "port {assigned} of the stopped container is free for others");
    trial.engine.launch(&id).await?;
    assert_eq!(port(&trial.engine, &id).await?, assigned);
    assert_eq!(trial.engine.converge(&spec).await.map_err(shown)?, id, "the assigned number is no change of the container");
    Ok(())
}

#[tokio::test]
async fn a_predecessor_that_stopped_for_its_port_answers_to_its_alias_after_a_failed_successor() -> Outcome<()> {
    let trial = Deployment { publishes: true, ..Deployment::new(WEB)? };
    let joining = json!({ "NetworkingConfig": { "EndpointsConfig": { (trial.project.network().name): {} } } });
    let neighbor = trial.engine.converge(&with_settings(echoing(&trial.project, "neighbor"), joining)?).await.map_err(shown)?;
    let first = trial.engine.converge(&trial.spec("web", "first")?).await.map_err(shown)?;
    let taken = PublishedPort::tcp(PORT, Ipv4Addr::LOCALHOST.into(), NonZero::new(port(&trial.engine, &first).await?));
    let mut second = ContainerSpec { probe: never_ready(), ..trial.spec("web", "second")? };
    second.body.host_config.get_or_insert_default().port_bindings = Some(publish([taken]));
    assert_matches!(refusal(trial.engine.converge(&second).await)?, DockerError::NotReady { name, .. } if name == second.name);
    assert_eq!(trial.held().await?, [Version::new(None, "", false), Version::new(Some("web"), "first", true)], "the first version runs again beside its neighbor");
    trial.engine.output(&neighbor, shell(&format!("nc -z web {PORT}"))).await.map_err(|failure| format!("`web` runs and its neighbor cannot reach it by name: {failure:?}"))?;
    Ok(())
}

#[tokio::test]
async fn a_predecessor_whose_port_somebody_took_returns_with_its_files_under_another() -> Outcome<()> {
    let trial = Deployment { publishes: true, ..Deployment::new(STORE)? };
    trial.converge(&trial.engine, "first").await?;
    trial.write().await?;
    let store = trial.project.container_name("store");
    let first = trial.engine.container(&store).await?.ok_or("nothing is named store")?.id;
    let drawn = port(&trial.engine, &first).await?;
    let unready = ContainerSpec { probe: Probe { check: Some(check("false")), within: Duration::from_secs(3), .. }, ..trial.spec("store", "second")? };
    let mut starts = pin!(changes(&trial.engine, &trial.project, &["start"]));
    let taking = async {
        trial.successor(&mut starts).await?;
        Outcome::Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, drawn)).await?)
    };
    let (refused, taken) = tokio::join!(trial.apply(&trial.engine, from_ref(&unready), BTreeSet::new()), timeout(ENDING, taking));
    let _taken = taken??;
    assert_matches!(refusal(refused)?, DockerError::NotReady { .. });
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    let current = trial.engine.renewed(&trial.project, &first).await?.ok_or("nothing runs in place of the first version")?;
    assert_eq!((current.name.as_str(), port(&trial.engine, &current.id).await? == drawn), (store.as_str(), false), "the name and the port of the first version");
    assert_eq!(trial.lost(trial.stored()).await?, [""; 0], "files the first version lost");
    trial.converge_without_writes("first").await
}

// --- [RETENTION]

#[rstest]
#[case::current(&[1], "third", &[("second", true)])]
#[case::previous(&[0], "third", &[("first", true)])]
#[case::both(&[0, 1], "second", &[("first", true)])]
#[tokio::test]
async fn replacement_preserves_revisions_in_use_by_clients(#[case] used: &[usize], #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = Deployment { keeps_predecessor: true, ..Deployment::new(WEB)? };
    let ids = trial.install_pair().await?;
    trial.recover().await?;
    assert_eq!(trial.held().await?, trial.serving("second", &[("first", true)]), "a recovery leaves the version that was kept");
    let listed = trial.engine.project_containers(&trial.project).await?;
    let current = listed.iter().filter(|held| trial.project.runs_currently(held)).filter_map(|held| held.id.as_ref()).collect::<Vec<_>>();
    assert_eq!(current, ids.last().as_slice(), "the version that was kept is not the current one: {ids:?}");
    let replaced = trial.apply(&trial.engine, &trial.specs("third")?, used.iter().filter_map(|&index| ids.get(index).cloned()).collect()).await;
    let is_serving = |failure: &DockerError| matches!(failure, DockerError::Conflict(conflicts) if conflicts.first().owner == ConflictOwner::Serving);
    assert_eq!(replaced.as_ref().err().map(|failures| failures.iter().all(is_serving)), (serving == "second").then_some(true), "{replaced:?}");
    assert_eq!(trial.held().await?, trial.serving(serving, aside));
    Ok(())
}

#[tokio::test]
async fn changing_the_first_member_replaces_all_retained_versions_in_the_set() -> Outcome<()> {
    let trial = Deployment { keeps_predecessor: true, ..Deployment::new(WEB_AND_STORE)? };
    trial.install_pair().await?;
    let changed = [trial.spec("web", "third")?, trial.spec("store", "second")?].map(|spec| ContainerSpec { keeps_predecessor: false, ..spec });
    trial.apply(&trial.engine, &changed, BTreeSet::new()).await.map_err(shown)?;
    assert_eq!(trial.held().await?, [Version::new(Some("store"), "second", true), Version::new(Some("web"), "third", true)]);
    Ok(())
}

#[rstest]
#[case::until_they_close(ENDING * 20, true)]
#[case::until_the_drain_ends(Duration::from_secs(1), false)]
#[tokio::test]
async fn a_predecessor_drains_existing_connections(#[case] drain: Duration, #[case] closes: bool) -> Outcome<()> {
    let trial = Deployment { drain, publishes: true, ..Deployment::new(WEB)? };
    trial.converge(&trial.engine, "first").await?;
    let web = trial.project.container_name("web");
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&trial.engine, &web).await?)).await?;
    echoed(&mut client).await?;
    let mut renames = pin!(changes(&trial.engine, &trial.project, &["rename"]));
    let using = async {
        while renames.try_next().await?.ok_or("Docker ended its events")?.1 != web {}
        if closes {
            assert!(timeout(Duration::from_secs(1), client.read(&mut [0])).await.is_err(), "the predecessor left its client");
            echoed(&mut client).await?;
        }
        Outcome::Ok((!closes).then_some(client))
    };
    let ended = timeout(4 * ENDING, async { tokio::join!(trial.converge(&trial.engine, "second"), timeout(ENDING, using)) }).await?;
    assert_matches!(ended, (Ok(()), Ok(Ok(_))), "the replacement, and the client of its predecessor");
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[rstest]
#[case::keeping(WEB, true)]
#[case::in_turn(WEB_AND_STORE, false)]
#[tokio::test]
async fn a_delayed_replacement_preserves_newer_deployments(#[case] names: &'static [&'static str], #[case] keeps_predecessor: bool) -> Outcome<()> {
    let trial = async |pause: Pause| {
        let (trial, point) = (Deployment { keeps_predecessor, ..Deployment::new(names)? }, Arc::clone(&pause.point));
        trial.converge(&trial.engine, "first").await?;
        let (docker, _wire) = cut(trial.home.path(), &point)?;
        let mut replacing = pin!(trial.converge(&docker, "second"));
        let paused = match pause.during(&mut replacing).await {
            Ok(paused) => paused,
            Err(unreached) => return unreached.output,
        };
        let overtaking = async || trial.converge(&trial.engine, "third").await;
        if overtaking().await.is_err() {
            overtaking().await.map_err(|failure| format!("two runs beside {point}: {failure}"))?;
        }
        paused.resume();
        let ended = replacing.await;
        docker.finished().await;
        let standing = trial.held().await?;
        assert!(trial.serving("third", &[]).iter().all(|made| standing.contains(made)), "the replacement {point} ended with {ended:?} and left {standing:?}");
        trial.converge(&trial.engine, "fourth").await.map_err(|failure| format!("the next run after {point}: {failure}"))?;
        let settled = trial.held().await?;
        assert!(trial.serving("fourth", &[]).iter().all(|made| settled.contains(made)), "the next run after {point} leaves {settled:?}");
        Outcome::Ok(())
    };
    Pause::before_each(4, async |pause| Box::pin(trial(pause)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}
