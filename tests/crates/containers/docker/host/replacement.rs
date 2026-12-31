use core::cell::{Cell, RefCell};
use core::{assert_matches, net::Ipv4Addr, pin::pin, time::Duration};
use std::{collections::BTreeSet, net::TcpListener, sync::Arc};

use bollard::models::{Mount, MountType};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt};
use http::Method;
use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_docker::containers::{Container, Exit, published_ports};
use zirbana_docker::projects::plan::{Desired, at_once};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ConflictReason, ContainerSpec, DockerError, NotReady, ProjectClient, Resource};
use zirbana_docker::{containers::exec::Limits, containers::files::Upload, containers::health::Probe};
use zirbana_faults::{Failpoint, Fault, Pause};

use super::{ENDING, ORDERS, Outcome, PORT, STORED, at_each_write, behind, changes, check, client, cut, echoed, on, orders, port, project, published, refusal, run_program, service};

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
    engine: ProjectClient,
    names: &'static [&'static str],
    revisions: Cell<u32> = Cell::new(0),
    keeps_predecessor: bool = false,
    removes_itself: bool = false,
    publishes: bool = false,
}

impl Deployment {
    fn new(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { engine: project("replacement")?, names, .. }) }

    fn keeping(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { keeps_predecessor: true, ..Self::new(names)? }) }

    fn removing_itself(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { removes_itself: true, ..Self::new(names)? }) }

    fn publishing(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { publishes: true, ..Self::new(names)? }) }

    fn next_revision(&self) -> String {
        self.revisions.update(|revision| revision + 1);
        format!("revision-{}", self.revisions.get())
    }

    fn spec(&self, name: &str, revision: &str) -> Outcome<ContainerSpec> {
        let data = json!({ "Type": "volume", "Source": self.engine.project.container_name("data"), "Target": "/data" });
        let mounts = [Some(data), self.removes_itself.then(|| json!({ "Type": "volume", "Target": "/scratch/" }))].into_iter().flatten().filter(|_| name == "store").collect::<Vec<_>>();
        let host = json!({ "Mounts": mounts, "AutoRemove": self.removes_itself, "PortBindings": self.publishes.then(published) });
        let probe = Probe { check: Some(check(&format!("nc -z 127.0.0.1 {PORT}"))), within: ENDING, .. };
        let uploads = self.removes_itself.then(|| Upload { path: REVISION.to_owned(), bytes: revision.as_bytes().to_vec().into(), .. }).into_iter().collect();
        let version = service(&self.engine.project, name, json!({ "Env": [format!("REVISION={revision}")], "HostConfig": host }))?;
        Ok(ContainerSpec { probe, uploads, keeps_predecessor: self.keeps_predecessor, ..version })
    }

    fn specs(&self, revision: &str) -> Outcome<Vec<ContainerSpec>> { self.names.iter().map(|name| self.spec(name, revision)).collect() }

    async fn apply(&self, docker: &ProjectClient, specs: &[ContainerSpec], serving: BTreeSet<String>) -> Result<(), DockerError> {
        let (containers, observed) = (NEVec::try_from_slice(specs).into_iter().collect(), docker.observe().await?);
        docker.apply(docker.plan(&Desired { containers, serving, .. }, &observed)?, at_once).await.into_result().map(drop)
    }

    async fn converge(&self, docker: &ProjectClient, revision: &str) -> Outcome<()> { Ok(Box::pin(self.apply(docker, &self.specs(revision)?, BTreeSet::new())).await?) }

    async fn recover(&self) -> Outcome<()> { Ok(self.engine.recover(|_| true).await?) }

    async fn held(&self) -> Outcome<Vec<Version>> {
        let network = self.engine.project.network().name;
        let service = |held: &Container| self.names.iter().copied().find(|name| held.name == self.engine.project.container_name(name));
        let answers = |held: &Container| {
            let aliases = held.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.aliases.as_deref());
            held.is_running() && aliases.into_iter().flatten().any(|alias| self.names.contains(&alias.as_str()))
        };
        Ok(self.engine.observe().await?.containers.iter().map(|held| Version::new(service(held), revision(held), answers(held))).sorted().collect())
    }

    fn serving(&self, revision: &str, aside: &[(&str, bool)]) -> Vec<Version> {
        let aside = aside.iter().map(|&(earlier, answers)| Version::new(None, earlier, answers));
        aside.chain(self.names.iter().map(|&name| Version::new(Some(name), revision, true))).sorted().collect()
    }

    async fn converge_without_writes(&self, revision: &str) -> Outcome<()> {
        let point = Fault::LostRequest.at(0);
        let (docker, _wire) = cut(&self.engine, &point)?;
        match (self.converge(&docker, revision).await, point.calls()) {
            (Ok(()), 0) => Ok(()),
            (ended, writes) => Err(format!("a repeated run of {revision} sends {writes} writes and ends with {ended:?}").into()),
        }
    }

    async fn install_pair(&self) -> Outcome<[String; 2]> {
        let web = async || Outcome::Ok(self.engine.container(&self.engine.project.container_name("web")).await?.map(|held| held.id).ok_or("nothing is named web")?);
        self.converge(&self.engine, "first").await?;
        let first = web().await?;
        self.converge(&self.engine, "second").await?;
        Ok([first, web().await?])
    }

    // --- [FILES]

    fn stored(&self) -> Vec<&'static str> {
        let paths = [(STORED, true), (SCRATCH, self.removes_itself)];
        paths.into_iter().filter_map(|(path, is_mounted)| (is_mounted && self.names.contains(&"store")).then_some(path)).collect()
    }

    fn written(&self) -> Vec<&'static str> { self.stored().into_iter().chain(self.removes_itself.then_some(WRITTEN)).collect() }

    async fn write(&self) -> Outcome<()> {
        let uploads = self.written().into_iter().map(|path| Upload { path: path.to_owned(), ..orders() }).collect::<Vec<_>>();
        Ok(self.engine.upload(&self.engine.project.container_name("store"), &uploads).await?)
    }

    async fn lost(&self, paths: Vec<&'static str>) -> Outcome<Vec<&'static str>> {
        let store = self.engine.project.container_name("store");
        let reading = join_all(paths.iter().map(|path| self.engine.read_file(&store, path, Limits { .. }))).await;
        let read = reading.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(paths.into_iter().zip(read).filter(|(_, held)| held.as_deref() != Some(ORDERS)).map(|(path, _)| path).collect())
    }
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Release,
    FailedRelease,
    Settle(Handover),
}

impl Operation {
    async fn run(self, trial: &Deployment, docker: &ProjectClient, next: &str) -> Outcome<()> {
        match self {
            Self::Release => trial.converge(docker, next).await,
            Self::FailedRelease => {
                let mut specs = trial.specs(next)?;
                specs.last_mut().into_iter().for_each(|last| last.probe = never_ready());
                match trial.apply(docker, &specs, BTreeSet::new()).await {
                    Err(DockerError::NotReady { .. }) => Ok(()),
                    ended => Err(format!("a version that never gets ready ended with {ended:?}").into()),
                }
            }
            Self::Settle(handover) => {
                let installed = docker.observe().await?.containers.into_iter().find(|held| revision(held) == next);
                Ok(OptionFuture::from(installed.as_ref().map(|held| docker.settle(&held.id, handover))).await.unwrap_or(Ok(()))?)
            }
        }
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

// --- [INTERRUPTION]

#[rstest]
#[case::a_release(|| Deployment::new(WEB), Operation::Release, Fault::CrashAfter, false)]
#[case::a_release_in_turn_after_a_lost_reply(|| Deployment::new(WEB_AND_STORE), Operation::Release, Fault::LostReply, false)]
#[case::a_release_in_turn_and_its_recovery(|| Deployment::new(WEB_AND_STORE), Operation::Release, Fault::CrashAfter, true)]
#[case::a_release_beside_a_copy_of_what_removes_itself(|| Deployment::removing_itself(STORE), Operation::Release, Fault::CrashAfter, true)]
#[case::a_release_beside_a_copy_and_the_next_one(|| Deployment::removing_itself(STORE), Operation::Release, Fault::CrashAfter, false)]
#[case::a_failed_release(|| Deployment::new(WEB), Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_whose_ports_somebody_takes(|| Deployment::publishing(WEB_AND_STORE), Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_beside_a_copy(|| Deployment::removing_itself(STORE), Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_beside_a_copy_after_a_lost_reply(|| Deployment::removing_itself(STORE), Operation::FailedRelease, Fault::LostReply, true)]
#[case::a_way_back(|| Deployment::keeping(WEB), Operation::Settle(Handover::RollBack), Fault::CrashAfter, false)]
#[case::a_way_back_in_turn_and_its_recovery(|| Deployment::keeping(WEB_AND_STORE), Operation::Settle(Handover::RollBack), Fault::CrashAfter, true)]
#[case::a_completion(|| Deployment::keeping(WEB), Operation::Settle(Handover::Complete), Fault::CrashAfter, false)]
#[tokio::test]
async fn one_whole_version_answers_with_its_files_wherever_this_was_interrupted(
    #[case] deploy: impl Fn() -> Outcome<Deployment>,
    #[case] operation: Operation,
    #[case] fault: Fault,
    #[case] recovers: bool,
) -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        if trial.keeps_predecessor {
            trial.converge(&trial.engine, next).await?;
        }
        let (lasting, files) = match operation {
            Operation::Release | Operation::Settle(Handover::Complete) => (next, trial.stored()),
            Operation::FailedRelease | Operation::Settle(Handover::RollBack) => (former, trial.written()),
        };
        let drawn = published_ports(&trial.engine.observe().await?.containers);
        let (docker, _wire) = cut(&trial.engine, point)?;
        let ended = run_program(point, operation.run(trial, &docker, next)).await?;
        OptionFuture::from((!point.is_crash()).then(|| docker.finished())).await;
        let left = trial.held().await?;
        assert!(trial.names != WEB || left.iter().any(|version| version.answers), "nobody answers after {point}: {left:?}");
        if !point.is_reached() {
            ended.ok_or("the run was killed")??;
            assert_eq!(left, trial.serving(lasting, &[]), "a run that nobody interrupted");
        }
        let _programs = drawn.iter().filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).ok()).collect::<Vec<_>>();
        if recovers {
            trial.recover().await?;
            let recovered = trial.held().await?;
            assert!([former, lasting].map(|version| trial.serving(version, &[])).contains(&recovered), "recovery after {point} turned {left:?} into {recovered:?}");
        }
        operation.run(trial, &trial.engine, next).await.map_err(|failure| format!("the same again after {left:?}: {failure}"))?;
        assert_eq!(trial.held().await?, trial.serving(lasting, &[]), "{point} left {left:?}");
        assert_eq!(trial.lost(files).await?, [""; 0], "files that are gone after {point}");
        trial.converge_without_writes(lasting).await?;
        Ok((!trial.removes_itself).then(|| lasting.to_owned()))
    };
    over_deployments(fault, deploy, trial).await
}

#[tokio::test]
async fn a_new_deployment_waits_for_a_cancelled_replacement() -> Outcome<()> {
    let trial = async |trial: &Deployment, point: &Arc<Failpoint>, [former, next]: [&str; 2]| {
        let (docker, _wire) = cut(&trial.engine, point)?;
        let ended = run_program(point, trial.converge(&docker, next)).await?;
        let (observed, replaced) = tokio::join!(docker.observe(), docker.replacements());
        assert_eq!(observed?.replacing(), BTreeSet::new(), "the next plan saw a replacement under way after {point}");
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
#[case::that_keeps_the_former_version(|| Deployment::keeping(WEB))]
#[case::in_turn(|| Deployment::new(WEB_AND_STORE))]
#[case::beside_a_copy_of_what_removes_itself(|| Deployment::removing_itself(STORE))]
#[tokio::test]
async fn a_release_held_up_at_any_write_leaves_a_newer_one_alone(#[case] deploy: impl Fn() -> Outcome<Deployment>) -> Outcome<()> {
    let trial = async |pause: Pause| {
        let (trial, point) = (deploy()?, Arc::clone(&pause.point));
        trial.converge(&trial.engine, "first").await?;
        let (docker, _wire) = cut(&trial.engine, &point)?;
        let mut delayed = pin!(trial.converge(&docker, "second"));
        let paused = match pause.during(&mut delayed).await {
            Ok(paused) => paused,
            Err(unreached) => return unreached.output,
        };
        if trial.converge(&trial.engine, "third").await.is_err() {
            trial.converge(&trial.engine, "third").await.map_err(|failure| format!("two runs beside {point}: {failure}"))?;
        }
        paused.resume();
        let ended = delayed.await;
        docker.finished().await;
        let left = trial.held().await?;
        assert!(trial.serving("third", &[]).iter().all(|version| left.contains(version)), "a release that {point} ended with {ended:?} and left {left:?}");
        trial.converge(&trial.engine, "fourth").await.map_err(|failure| format!("the next run after {point}: {failure}"))?;
        let next = trial.held().await?;
        assert!(trial.serving("fourth", &[]).iter().all(|version| next.contains(version)), "the next run after {point} left {next:?}");
        Outcome::Ok(())
    };
    Pause::before_each(4, async |pause| Box::pin(trial(pause)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

// --- [HANDOVER]

#[rstest]
#[case::by_the_next_run(WEB, async |trial: &Deployment| trial.converge(&trial.engine, "second").await, "second")]
#[case::by_a_recovery(WEB_AND_STORE, async |trial: &Deployment| trial.recover().await, "first")]
#[tokio::test]
async fn an_installed_successor_that_ended_before_its_handover_gives_way(
    #[case] names: &'static [&'static str],
    #[case] settle: impl AsyncFn(&Deployment) -> Outcome<()>,
    #[case] serving: &str,
) -> Outcome<()> {
    let trial = Deployment::new(names)?;
    trial.converge(&trial.engine, "first").await?;
    let (point, installed) = (Fault::CrashAfter.at(0), format!("name={}", trial.engine.project.container_name("web")));
    let (docker, _wire) = behind(&trial.engine, &point, move |_, uri| uri.path().ends_with("/rename") && uri.query() == Some(installed.as_str()))?;
    assert!(run_program(&point, trial.converge(&docker, "second")).await?.is_none(), "the run ended before its successor got its name");
    for held in trial.engine.observe().await?.containers.iter().filter(|held| revision(held) == "second") {
        trial.engine.stop(&held.id).await?;
    }
    settle(&trial).await?;
    assert_eq!(trial.held().await?, trial.serving(serving, &[]));
    Ok(())
}

#[tokio::test]
async fn a_version_that_ends_before_docker_would_restart_it_leaves_the_former_one_answering() -> Outcome<()> {
    let (trial, enabling) = (Deployment::new(WEB)?, Pause::before(0));
    trial.converge(&trial.engine, "first").await?;
    let (docker, _wire) = behind(&trial.engine, &enabling.point, on("/update"))?;
    let next = trial.spec("web", "second")?;
    let mut replacing = pin!(docker.install(&next));
    let enabling = timeout(ENDING, enabling.during(&mut replacing)).await??;
    let successor = trial.engine.observe().await?.containers.into_iter().find(|held| revision(held) == "second").ok_or("missing successor")?.id;
    trial.engine.stop(&successor).await?;
    enabling.resume();
    assert_matches!(refusal(replacing.await)?, DockerError::NotReady { reason: NotReady::Exited { exit: Some(Exit { status: 137 | 143, .. }), .. }, .. });
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    Ok(())
}

#[rstest]
#[case::one_that_ran_and_removes_itself(|| Deployment::removing_itself(WEB), true, "/connect", true)]
#[case::the_same_at_the_last_moment(|| Deployment::removing_itself(WEB), true, "/rename", true)]
#[case::one_that_never_started_and_removes_itself(|| Deployment::removing_itself(WEB), false, "/rename", true)]
#[case::one_that_only_somebody_else_removes(|| Deployment::new(WEB), true, "/rename", false)]
#[tokio::test]
async fn a_former_version_that_is_gone_stops_its_release_unless_it_removes_itself(
    #[case] deploy: impl Fn() -> Outcome<Deployment>,
    #[case] started: bool,
    #[case] request: &'static str,
    #[case] is_released: bool,
) -> Outcome<()> {
    let (trial, reached) = (deploy()?, Pause::before(0));
    let (former, next) = (ContainerSpec { started, ..trial.spec("web", "first")? }, trial.spec("web", "second")?);
    trial.engine.install(&former).await?;
    let (docker, _wire) = behind(&trial.engine, &reached.point, on(request))?;
    let mut replacing = pin!(docker.install(&next));
    let reached = timeout(ENDING, reached.during(&mut replacing)).await??;
    trial.engine.remove(&former.name).await?;
    reached.resume();
    let has_changed = match replacing.await {
        Ok(_) => false,
        Err(DockerError::InputChanged { resource: Resource::Container(name) }) if name == former.name => true,
        Err(failure) => return Err(failure.into()),
    };
    let left = if is_released { trial.serving("second", &[]) } else { Vec::new() };
    assert_eq!((has_changed, trial.held().await?), (!is_released, left));
    Ok(())
}

#[tokio::test]
async fn a_former_version_that_is_withdrawn_in_the_middle_of_its_way_back_serves_on() -> Outcome<()> {
    let (trial, point) = (Deployment::new(STORE)?, Fault::CrashAfter.at(0));
    trial.converge(&trial.engine, "first").await?;
    trial.write().await?;
    let stored = async || Outcome::Ok(trial.engine.container(&trial.engine.project.container_name("store")).await?.map(|held| held.id));
    let former = stored().await?.ok_or("nothing is named store")?;
    let (docker, _wire) = behind(&trial.engine, &point, |method, _| *method == Method::DELETE)?;
    assert!(run_program(&point, Operation::FailedRelease.run(&trial, &docker, "second")).await?.is_none(), "the run went on once the version that failed was gone");
    assert_eq!(trial.held().await?, [Version::new(None, "first", false)], "the former version set aside, before it runs again");
    trial.engine.withdraw(&former).await?;
    assert_eq!((trial.held().await?, stored().await?), (trial.serving("first", &[]), Some(former)));
    assert_eq!(trial.lost(trial.written()).await?, [""; 0], "files that are gone");
    Ok(())
}

#[tokio::test]
async fn a_version_that_stores_is_announced_before_it_stops_and_has_ended_before_the_next_one_starts() -> Outcome<()> {
    let trial = Deployment::new(STORE)?;
    let (asked, events) = (RefCell::new(Vec::new()), changes(&trial.engine, &["start", "die"]).map_ok(|(action, _)| action));
    for (revision, admits, left) in [
        (Some("first"), true, trial.serving("first", &[])),
        (Some("second"), false, trial.serving("first", &[])),
        (Some("second"), true, trial.serving("second", &[])),
        (None, false, trial.serving("second", &[])),
        (None, true, Vec::new()),
    ] {
        let mut slow = revision.map(|revision| trial.spec("store", revision)).transpose()?;
        slow.iter_mut().for_each(|store| store.body.stop_timeout = Some(2));
        let plan = trial.engine.plan(&Desired { containers: slow.into_iter().map(NEVec::new).collect(), .. }, &trial.engine.observe().await?)?;
        let announced = async |leaving: &[Container]| {
            asked.borrow_mut().extend(leaving.iter().map(|container| (container.name.clone(), container.is_running())));
            admits.ok_or(DockerError::OwnerTimeout)
        };
        let failed = trial.engine.apply(plan, announced).await.failed;
        assert_eq!((failed.len(), trial.held().await?), (usize::from(!admits), left), "{revision:?}, admitted by its caller: {admits}. {failed:?}");
    }
    assert_eq!(asked.take(), vec![(trial.engine.project.container_name("store"), true); 4], "each time the caller sees the version that serves");
    assert_eq!(timeout(ENDING, events.take(4).try_collect::<Vec<_>>()).await??, ["start", "die", "start", "die"]);
    Ok(())
}

#[tokio::test]
async fn rollback_restores_the_bind_mount_at_the_failed_upload_path() -> Outcome<()> {
    let (trial, home) = (Deployment::removing_itself(STORE)?, TempDir::new_in("/tmp")?);
    let source = home.path().join("revision");
    fs_err::write(&source, "stated")?;
    let mount = Mount { typ: Some(MountType::BIND), source: source.to_str().map(str::to_owned), target: Some(REVISION.to_owned()), ..Mount::default() };
    let mut first = ContainerSpec { uploads: Vec::new(), ..trial.spec("store", "first")? };
    first.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
    let second = ContainerSpec { probe: never_ready(), ..trial.spec("store", "second")? };
    trial.apply(&trial.engine, &[first], BTreeSet::new()).await?;
    assert_matches!(refusal(trial.apply(&trial.engine, &[second], BTreeSet::new()).await)?, DockerError::NotReady { .. });
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    assert_eq!(fs_err::read_to_string(&source)?, "stated");
    Ok(())
}

#[tokio::test]
async fn a_plan_made_before_its_containers_went_away_replaces_one_and_keeps_the_other_removed() -> Outcome<()> {
    let trial = Deployment::new(WEB_AND_STORE)?;
    trial.converge(&trial.engine, "first").await?;
    let observed = trial.engine.observe().await?;
    let plan = trial.engine.plan(&trial.spec("web", "second")?.into(), &observed)?;
    for held in &observed.containers {
        trial.engine.remove(&held.id).await?;
    }
    trial.engine.apply(plan, at_once).await.into_result()?;
    assert_eq!(trial.held().await?, [Version::new(Some("web"), "second", true)]);
    Ok(())
}

// --- [RETENTION]

#[rstest]
#[case::current(&[1], "third", &[("second", true)])]
#[case::previous(&[0], "third", &[("first", true)])]
#[case::both(&[0, 1], "second", &[("first", true)])]
#[tokio::test]
async fn replacement_preserves_revisions_in_use_by_clients(#[case] used: &[usize], #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = Deployment::keeping(WEB)?;
    let ids = trial.install_pair().await?;
    trial.recover().await?;
    assert_eq!(trial.held().await?, trial.serving("second", &[("first", true)]), "a recovery leaves the version that was kept");
    let listed = trial.engine.summaries().await?;
    let current = listed.iter().filter(|held| trial.engine.project.runs_currently(held)).filter_map(|held| held.id.as_ref()).collect::<Vec<_>>();
    assert_eq!(current, ids.last().as_slice(), "the version that was kept is not the current one: {ids:?}");
    let replaced = trial.apply(&trial.engine, &trial.specs("third")?, used.iter().filter_map(|&index| ids.get(index).cloned()).collect()).await;
    let is_serving = |failure: &DockerError| matches!(failure, DockerError::Conflict(conflicts) if conflicts.first().reason == ConflictReason::Serving);
    assert_eq!(replaced.as_ref().err().map(|refused| refused.failures().all(is_serving)), (serving == "second").then_some(true), "{replaced:?}");
    assert_eq!(trial.held().await?, trial.serving(serving, aside));
    Ok(())
}

#[rstest]
#[case::by_the_next_release(async |trial: &Deployment, _: &str| trial.converge(&trial.engine, "second").await)]
#[case::by_its_id(async |trial: &Deployment, web: &str| Ok(trial.engine.start_again(web, None, ENDING).await.map(drop)?))]
#[tokio::test]
async fn a_version_that_lost_its_port_beside_the_former_one_starts_as_its_copy_alone(#[case] start: impl AsyncFn(&Deployment, &str) -> Outcome<()>) -> Outcome<()> {
    let trial = Deployment { publishes: true, ..Deployment::keeping(WEB)? };
    let [_, web] = trial.install_pair().await?;
    let drawn = port(&trial.engine, &web).await?;
    trial.engine.stop(&web).await?;
    let _program = TcpListener::bind((Ipv4Addr::LOCALHOST, drawn))?;
    start(&trial, &web).await?;
    trial.recover().await?;
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    let current = trial.engine.current(&web).await?.ok_or("nothing runs in place of the version")?;
    assert_ne!(port(&trial.engine, &current.id).await?, drawn, "the port of the copy");
    Ok(())
}

#[tokio::test]
async fn changing_the_first_member_replaces_all_retained_versions_in_the_set() -> Outcome<()> {
    let trial = Deployment::keeping(WEB_AND_STORE)?;
    trial.install_pair().await?;
    let changed = [trial.spec("web", "third")?, trial.spec("store", "second")?].map(|spec| ContainerSpec { keeps_predecessor: false, ..spec });
    trial.apply(&trial.engine, &changed, BTreeSet::new()).await?;
    assert_eq!(trial.held().await?, [Version::new(Some("store"), "second", true), Version::new(Some("web"), "third", true)]);
    Ok(())
}

#[tokio::test]
async fn a_successor_starts_once_and_its_predecessor_serves_its_clients_until_they_leave() -> Outcome<()> {
    let trial = Deployment::publishing(WEB)?;
    let version = |revision| {
        let mut once = ContainerSpec { drain: 20 * ENDING, ..trial.spec("web", revision)? };
        once.body.entrypoint = Some(["sh", "-c", &format!("mkdir /tmp/once && exec nc -lk -p {PORT} -e cat")].map(str::to_owned).into());
        Outcome::Ok(once)
    };
    let mut client = client(&trial.engine, &trial.engine.install(&version("first")?).await?).await?;
    let mut renames = pin!(changes(&trial.engine, &["rename"]));
    let using = async {
        while renames.try_next().await?.ok_or("Docker ended its events")?.1 != trial.engine.project.container_name("web") {}
        assert!(timeout(Duration::from_secs(1), client.read(&mut [0])).await.is_err(), "the predecessor left its client");
        echoed(&mut client).await?;
        drop(client);
        Outcome::Ok(())
    };
    let next = version("second")?;
    let ended = tokio::join!(timeout(4 * ENDING, trial.engine.install(&next)), timeout(ENDING, using));
    assert_matches!(ended, (Ok(Ok(_)), Ok(Ok(()))), "the replacement, and the client of its predecessor");
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}
