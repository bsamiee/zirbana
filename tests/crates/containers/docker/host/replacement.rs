use core::{assert_matches, cell::RefCell, net::Ipv4Addr, pin::pin, slice, time::Duration};
use std::{collections::BTreeSet, io::ErrorKind, net::TcpListener, sync::Arc};

use bollard::models::{HostConfig, Mount, MountType};
use futures::future::{TryFutureExt, join_all};
use itertools::{Itertools, iproduct};
use nonempty_collections::NEVec;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_docker::containers::{Container, events::Action, files::Upload, health::Probe, published_ports};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_docker_tests::{Call, events_during};
use zirbana_faults::{Failpoint, Fault, Pause};

use super::{ENDING, ORDERS, Outcome, PORT, STORED, Shop, at_each_write, check, echoed, orders, publishing, shell};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    service: Option<String>,
    revision: String,
    answers: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Former {
    Goes,
    Stays,
    RemovesItself,
}

#[derive(Debug, Clone, Copy)]
struct Shape {
    names: &'static [&'static str],
    former: Former = Former::Goes,
    publishes: bool = false,
    starts: bool = true,
}

#[derive(derive_more::Deref)]
struct Deployment {
    #[deref]
    shop: Shop,
    shape: Shape,
}

impl Deployment {
    fn open(shape: Shape) -> Outcome<Self> { Ok(Self { shop: Shop::open("replacement")?, shape }) }
    fn through(&self, shop: &Shop) -> Self { Self { shop: shop.clone(), shape: self.shape } }

    // --- [RELEASES]

    fn spec(&self, name: &str, revision: &str) -> ContainerSpec {
        let Shape { former, publishes, starts: started, .. } = self.shape;
        let removes_itself = former == Former::RemovesItself;
        let volume = |source, target: &str| Mount { typ: Some(MountType::VOLUME), source, target: Some(target.to_owned()), ..Mount::default() };
        let mounts = [Some(volume(Some(self.project.container_name("data")), "/data")), removes_itself.then(|| volume(None, "/scratch/"))];
        let mounts = Some(mounts.into_iter().flatten().filter(|_| name == "store").collect());
        let host = HostConfig { mounts, auto_remove: Some(removes_itself), port_bindings: publishing(None).port_bindings.filter(|_| publishes), ..HostConfig::default() };
        let probe = Probe { check: Some(check(&format!("nc -z 127.0.0.1 {PORT} && test ! -e /tmp/refused"))), within: ENDING, .. };
        let uploads = removes_itself.then(|| Upload { path: REVISION.to_owned(), bytes: revision.as_bytes().to_vec().into(), .. }).into_iter().collect();
        ContainerSpec { probe, uploads, keeps_predecessor: former == Former::Stays, started, ..self.service(name, Some(vec![format!("REVISION={revision}")]), host) }
    }

    fn specs(&self, revision: &str) -> Vec<ContainerSpec> { self.shape.names.iter().map(|name| self.spec(name, revision)).collect() }

    async fn release(&self, specs: &[ContainerSpec], used: &[&str]) -> Result<(), DockerError> {
        let observed = self.observe().await?;
        let serving = observed.containers.iter().filter(|held| used.contains(&revision(held))).map(|held| held.id.clone()).collect();
        let plan = self.plan(&Desired { containers: NEVec::try_from_slice(specs).into_iter().collect(), serving, .. }, &observed)?;
        self.apply(plan).await.map(drop)
    }

    async fn converge(&self, revision: &str) -> Result<(), DockerError> { Box::pin(self.release(&self.specs(revision), &[])).await }

    // --- [OBSERVATIONS]

    async fn held(&self) -> Outcome<Vec<Version>> {
        let (observed, network) = (self.observe().await?, self.project.network().name);
        let current = observed.listed.iter().filter(|listed| self.project.runs_currently(listed)).filter_map(|listed| listed.id.as_deref()).collect::<BTreeSet<_>>();
        let reading = observed.containers.iter().map(async |held| {
            let endpoint = held.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network));
            let is_named = endpoint.into_iter().flat_map(|endpoint| endpoint.aliases.iter().flatten()).any(|alias| self.shape.names.contains(&alias.as_str()));
            let service = held.name.rsplit('.').next().filter(|_| current.contains(held.id.as_str())).map(str::to_owned);
            Ok::<_, DockerError>(Version { service, revision: revision(held).to_owned(), answers: is_named && held.is_running() && self.readiness(held, Duration::ZERO).await?.1.is_none() })
        });
        Ok(join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().sorted().collect())
    }

    fn serving(&self, revisions: &[&str]) -> Vec<Version> {
        let versions = revisions.iter().enumerate().flat_map(|(age, revision)| {
            let version = move |&name: &&str| Version { service: (age == 0).then(|| name.to_owned()), revision: (*revision).to_owned(), answers: self.shape.starts };
            self.shape.names.iter().map(version)
        });
        versions.sorted().collect()
    }

    async fn serves(&self, revision: &str) -> Outcome<()> {
        let held = self.held().await?;
        let is_whole = self.serving(&[revision]).iter().all(|version| held.contains(version));
        is_whole.then_some(()).ok_or_else(|| format!("{revision} does not serve: {held:?}").into())
    }

    async fn version(&self, wanted: &str) -> Result<Container, DockerError> {
        self.observe().await?.containers.into_iter().find(|held| revision(held) == wanted).ok_or_else(|| DockerError::missing(wanted))
    }

    // --- [DISTURBANCES]

    async fn remove_former(&self) -> Result<(), DockerError> { self.remove(&self.version("first").await?.id).await }
    async fn end_successor(&self) -> Result<(), DockerError> { self.stop(&self.version("second").await?.id).await }
    async fn break_successor(&self) -> Result<(), DockerError> { self.commands(&self.version("second").await?.id).exec(shell("touch /tmp/refused")).await.map(drop) }

    async fn lose_port(&self, revision: &str) -> Result<(String, TcpListener), DockerError> {
        let held = self.version(revision).await?;
        self.stop(&held.id).await?;
        let drawn = published_ports(slice::from_ref(&held)).into_iter().next().ok_or_else(|| DockerError::missing("published port"))?;
        Ok((held.id, TcpListener::bind((Ipv4Addr::LOCALHOST, drawn.get()))?))
    }
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Release,
    FailedRelease,
    Settle(Handover),
}

impl Operation {
    async fn run(self, trial: &Deployment, next: &str) -> Result<(), DockerError> {
        match self {
            Self::Release => trial.converge(next).await,
            Self::FailedRelease => {
                let mut specs = trial.specs(next);
                specs.last_mut().into_iter().for_each(|last| last.probe = Probe { check: Some(check("false")), within: Duration::from_millis(500), .. });
                match trial.release(&specs, &[]).await {
                    Err(DockerError::NotReady { .. }) => Ok(()),
                    ended => ended,
                }
            }
            Self::Settle(handover) => match trial.version(next).await {
                Err(DockerError::Missing { .. }) => Ok(()),
                installed => trial.settle(&installed?.id, handover).await,
            },
        }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const WEB: Shape = Shape { names: &["web"], .. };
const KEPT: Shape = Shape { former: Former::Stays, ..WEB };
const STORE: Shape = Shape { names: &["store"], .. };
const TEMPORARY: Shape = Shape { former: Former::RemovesItself, ..STORE };
const WEB_AND_STORE: Shape = Shape { names: &["web", "store"], .. };

const REVISION: &str = "/settings/revision";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn revision(held: &Container) -> &str {
    let environment = held.inspection.config.as_ref().and_then(|config| config.env.as_deref()).unwrap_or_default();
    environment.iter().find_map(|entry| entry.strip_prefix("REVISION=")).unwrap_or_default()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTION]

#[rstest]
#[case::a_release(WEB, Operation::Release, Fault::CrashAfter, false)]
#[case::a_release_in_turn_after_a_lost_reply(WEB_AND_STORE, Operation::Release, Fault::LostReply, false)]
#[case::a_release_in_turn_and_its_recovery(WEB_AND_STORE, Operation::Release, Fault::CrashAfter, true)]
#[case::a_release_in_turn_whose_caller_leaves(WEB_AND_STORE, Operation::Release, Fault::Cancellation, true)]
#[case::a_release_beside_a_copy_of_what_removes_itself(TEMPORARY, Operation::Release, Fault::CrashAfter, true)]
#[case::a_release_beside_a_copy_and_the_next_one(TEMPORARY, Operation::Release, Fault::CrashAfter, false)]
#[case::a_failed_release(WEB, Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_whose_ports_somebody_takes(Shape { publishes: true, ..WEB_AND_STORE }, Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_beside_a_copy(TEMPORARY, Operation::FailedRelease, Fault::CrashAfter, true)]
#[case::a_failed_release_beside_a_copy_after_a_lost_reply(TEMPORARY, Operation::FailedRelease, Fault::LostReply, true)]
#[case::a_way_back(KEPT, Operation::Settle(Handover::RollBack), Fault::CrashAfter, false)]
#[case::a_way_back_in_turn_and_its_recovery(Shape { former: Former::Stays, ..WEB_AND_STORE }, Operation::Settle(Handover::RollBack), Fault::CrashAfter, true)]
#[case::a_completion(KEPT, Operation::Settle(Handover::Complete), Fault::CrashAfter, false)]
#[tokio::test]
async fn one_whole_version_answers_with_its_files_wherever_this_was_interrupted(#[case] shape: Shape, #[case] operation: Operation, #[case] fault: Fault, #[case] recovers: bool) -> Outcome<()> {
    const FILES: [&str; 3] = [STORED, "/scratch/orders", "/settings/written"];
    let idle = RefCell::new(Vec::new());
    let trial = async |point: &Arc<Failpoint>| {
        let deployed = idle.borrow_mut().pop();
        let (trial, former) = match deployed {
            Some(deployed) => deployed,
            None => {
                let trial = Deployment::open(shape)?;
                trial.converge("first").await?;
                (trial, "first".to_owned())
            }
        };
        let next = point.to_string();
        for name in shape.names {
            trial.upload(&trial.project.container_name(name), &FILES.map(|path| Upload { path: path.to_owned(), ..orders() })).await?;
        }
        if shape.former == Former::Stays {
            trial.converge(&next).await?;
        }
        let lasting = match operation {
            Operation::Release | Operation::Settle(Handover::Complete) => &next,
            Operation::FailedRelease | Operation::Settle(Handover::RollBack) => &former,
        };
        let drawn = published_ports(&trial.observe().await?.containers);
        let docker = trial.cut(point, Call::is_write)?;
        let ended = docker.run(operation.run(&trial.through(&docker), &next)).await?;
        if !point.is_crash() {
            let (observed, begun) = tokio::join!(docker.observe(), docker.replacements());
            assert!(fault != Fault::Cancellation || observed?.replacing().is_empty() && begun?.is_empty(), "the next run sees a replacement under way after {point}");
            docker.finished().await;
        }
        let left = trial.held().await?;
        assert!(shape.names != WEB.names || left.iter().any(|version| version.answers), "nobody answers after {point}: {left:?}");
        if !point.is_reached() {
            ended.ok_or("the run was killed")??;
            assert_eq!(left, trial.serving(&[lasting]), "a run that nobody interrupted");
        }
        let _programs = drawn.iter().filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).ok()).collect::<Vec<_>>();
        if recovers {
            trial.recover(|_| true).await?;
            let recovered = trial.held().await?;
            assert!([&former, lasting].map(|version| trial.serving(&[version])).contains(&recovered), "recovery after {point} turned {left:?} into {recovered:?}");
        }
        operation.run(&trial, &next).await.map_err(|failure| format!("the same again after {left:?}: {failure}"))?;
        assert_eq!(trial.held().await?, trial.serving(&[lasting]), "{point} left {left:?}");

        for (held, path) in iproduct!(trial.observe().await?.containers, FILES) {
            let lasts = *lasting == former || held.inspection.mounts.iter().flatten().filter_map(|mount| mount.destination.as_deref()).any(|folder| path.starts_with(folder));
            assert_eq!(trial.read_file(&held.id, path).await?.as_deref(), lasts.then_some(ORDERS), "{path} in {} after {point}", held.name);
        }
        let writes = Failpoint::off();
        let counted = trial.cut(&writes, Call::is_write)?;
        trial.through(&counted).converge(lasting).await?;
        assert_eq!(writes.calls(), 0, "writes of a repeated run of {lasting}");
        let lasting = lasting.clone();
        idle.borrow_mut().extend((shape.former != Former::RemovesItself).then_some((trial, lasting)));
        Ok(())
    };
    at_each_write(fault, trial).await
}

#[rstest]
#[case::that_keeps_the_former_version(KEPT)]
#[case::in_turn(WEB_AND_STORE)]
#[case::beside_a_copy_of_what_removes_itself(TEMPORARY)]
#[tokio::test]
async fn a_release_held_up_at_any_write_leaves_a_newer_one_alone(#[case] shape: Shape) -> Outcome<()> {
    let trial = async |point: &Arc<Failpoint>| {
        let trial = Deployment::open(shape)?;
        trial.converge("first").await?;
        let docker = trial.cut(point, Call::is_write)?;
        let held_up = trial.through(&docker);
        let (ended, installed) = point.preempt(held_up.converge("second"), trial.converge("third").or_else(|_| trial.converge("third"))).await;
        installed?;
        assert!(point.is_reached() || matches!(ended, Some(Ok(()))), "a release that nobody held up ended with {ended:?}");
        docker.finished().await;
        trial.serves("third").await?;
        trial.converge("fourth").await?;
        trial.serves("fourth").await
    };
    at_each_write(Fault::DelayedRequest, trial).await
}

#[rstest]
#[case::a_successor_ends_before_docker_would_restart_it(WEB, Deployment::end_successor, &["first"], ErrorKind::Other, Fault::DelayedRequest.at(0), Call::is_update)]
#[case::the_former_version_removes_itself(Shape { former: Former::RemovesItself, ..WEB }, Deployment::remove_former, &["second"], _, Fault::DelayedRequest.at(0), Call::is_connect)]
#[case::one_that_never_started_removes_itself(
    Shape { former: Former::RemovesItself, starts: false, ..WEB },
    Deployment::remove_former,
    &["second"],
    _,
    Fault::DelayedRequest.at(0),
    Call::is_rename
)]
#[case::somebody_removes_the_former_version(WEB, Deployment::remove_former, &[], ErrorKind::ResourceBusy, Fault::DelayedRequest.at(0), Call::is_rename)]
#[case::the_former_version_is_withdrawn_in_the_middle_of_its_way_back(
    STORE,
    async |trial: &Deployment| trial.withdraw(&trial.version("first").await?.id).await,
    &["first"],
    _,
    Fault::CrashAfter.at(0),
    Call::is_remove,
    Operation::FailedRelease
)]
#[case::an_installed_successor_is_withdrawn(KEPT, async |trial: &Deployment| trial.withdraw(&trial.version("second").await?.id).await, &["first"])]
#[case::an_installed_successor_is_withdrawn_and_then_the_version_that_replaced_none(
    KEPT,
    async |trial: &Deployment| {
        trial.withdraw(&trial.version("second").await?.id).await?;
        trial.withdraw(&trial.version("first").await?.id).await
    },
    &[]
)]
#[case::an_installed_successor_ended(WEB, async |trial: &Deployment| trial.end_successor().and_then(|()| trial.converge("second")).await, &["second"])]
#[case::an_installed_successor_refuses(
    WEB,
    async |trial: &Deployment| {
        trial.break_successor().await?;
        trial.install(&trial.spec("web", "second")).await.map(drop)
    },
    &["second"]
)]
#[case::an_installed_successor_refuses_though_its_plan_saw_it_run(
    WEB,
    async |trial: &Deployment| trial.break_successor().and_then(|()| trial.converge("second")).await,
    &["first"],
    ErrorKind::Other
)]
#[case::a_version_loses_its_port_beside_the_one_it_keeps(
    Shape { publishes: true, ..KEPT },
    async |trial: &Deployment| {
        let (web, _program) = trial.lose_port("second").await?;
        trial.start_again(&web, None, ENDING).await?;
        trial.recover(|_| true).await?;
        trial.relaunch(&web).await.map(drop)
    },
    &["second"]
)]
#[case::the_version_it_keeps_waits_for_its_own_port(
    Shape { publishes: true, ..KEPT },
    async |trial: &Deployment| {
        trial.recover(|_| true).await?;
        let (kept, program) = trial.lose_port("first").await?;
        let refused = trial.start_again(&kept, None, ENDING).await;
        drop(program);
        trial.start_again(&kept, None, ENDING).await?;
        refused.map(drop)
    },
    &["second", "first"],
    ErrorKind::ResourceBusy
)]
#[case::clients_use_the_current_version(KEPT, async |trial: &Deployment| trial.release(&trial.specs("third"), &["second"]).await, &["third", "second"])]
#[case::clients_use_the_version_it_keeps(KEPT, async |trial: &Deployment| trial.release(&trial.specs("third"), &["first"]).await, &["third", "first"])]
#[case::clients_use_both(KEPT, async |trial: &Deployment| trial.release(&trial.specs("third"), &["first", "second"]).await, &["second", "first"], ErrorKind::AlreadyExists)]
#[case::the_next_version_keeps_none(
    KEPT,
    async |trial: &Deployment| trial.release(&[ContainerSpec { keeps_predecessor: false, ..trial.spec("web", "third") }], &[]).await,
    &["third"]
)]
#[tokio::test]
async fn a_release_goes_by_what_happened_to_its_containers_and_the_next_one_installs(
    #[case] shape: Shape,
    #[case] meanwhile: impl AsyncFn(&Deployment) -> Result<(), DockerError>,
    #[case] serving: &[&str],
    #[case(opt)] refusal: Option<ErrorKind>,
    #[case(default(Fault::CrashAfter.at(1)))] point: Arc<Failpoint>,
    #[case(default(Call::is_rename))] is_moment: fn(&Call) -> bool,
    #[case(default(Operation::Release))] operation: Operation,
) -> Outcome<()> {
    let trial = Deployment::open(shape)?;
    trial.converge("first").await?;
    let docker = trial.cut(&point, is_moment)?;
    let interrupted = trial.through(&docker);
    let (released, happened) = point.preempt(docker.run(operation.run(&interrupted, "second")), meanwhile(&trial)).await;
    let ended = released.transpose()?.flatten().unwrap_or(Ok(())).and(happened);
    assert!(point.is_reached(), "the release ended with {ended:?} before {point}");
    assert_eq!((ended.as_ref().err().map(DockerError::kind), trial.held().await?), (refusal, trial.serving(serving)), "{ended:?}");
    trial.converge("fourth").await?;
    trial.serves("fourth").await
}

// --- [HANDOVER]

#[tokio::test]
async fn a_version_that_stores_is_announced_before_it_stops_and_has_ended_before_the_next_one_starts() -> Outcome<()> {
    let trial = Deployment::open(STORE)?;
    let asked = RefCell::new(Vec::new());
    let versions = async {
        for (revision, admits, left) in [
            (Some("first"), true, trial.serving(&["first"])),
            (Some("second"), false, trial.serving(&["first"])),
            (Some("second"), true, trial.serving(&["second"])),
            (None, false, trial.serving(&["second"])),
            (None, true, Vec::new()),
        ] {
            let mut slow = revision.map(|revision| trial.spec("store", revision));
            slow.iter_mut().for_each(|store| store.body.stop_timeout = Some(2));
            let plan = trial.plan(&Desired { containers: slow.into_iter().map(NEVec::new).collect(), .. }, &trial.observe().await?)?;
            let announced = async |leaving: &[Container]| {
                asked.borrow_mut().extend(leaving.iter().map(|container| (container.name.clone(), container.is_running())));
                admits.ok_or(DockerError::OwnerTimeout)
            };
            let failed = trial.apply_with(plan, announced).await.failed;
            assert_eq!((failed.len(), trial.held().await?), (usize::from(!admits), left), "{revision:?}, admitted by its caller: {admits}. {failed:?}");
        }
        Outcome::Ok(())
    };
    let (done, events) = events_during(&trial, versions).await?;
    done?;
    assert_eq!(asked.take(), vec![(trial.project.container_name("store"), true); 4], "each time the caller sees the version that serves");
    let runs = events.into_iter().filter(|event| matches!(event.action, Action::Started | Action::Exited { .. })).map(|event| event.action == Action::Started);
    assert_eq!(runs.collect::<Vec<_>>(), [true, false, true, false], "each version starts once the one before it has ended");
    Ok(())
}

#[tokio::test]
async fn rollback_restores_the_bind_mount_at_the_failed_upload_path() -> Outcome<()> {
    let (trial, home) = (Deployment::open(TEMPORARY)?, TempDir::new_in("/tmp")?);
    let source = home.path().join("revision");
    fs_err::write(&source, "stated")?;
    let mount = Mount { typ: Some(MountType::BIND), source: source.to_str().map(str::to_owned), target: Some(REVISION.to_owned()), ..Mount::default() };
    let mut first = ContainerSpec { uploads: Vec::new(), ..trial.spec("store", "first") };
    first.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
    trial.release(&[first], &[]).await?;
    Operation::FailedRelease.run(&trial, "second").await?;
    assert_eq!(trial.held().await?, trial.serving(&["first"]));
    assert_eq!(fs_err::read_to_string(&source)?, "stated");
    Ok(())
}

#[tokio::test]
async fn a_successor_starts_once_and_its_predecessor_serves_its_clients_until_they_leave() -> Outcome<()> {
    let trial = Deployment::open(Shape { publishes: true, ..WEB })?;
    let version = |revision| {
        let mut once = ContainerSpec { drain: 20 * ENDING, ..trial.spec("web", revision) };
        once.body.entrypoint = Some(shell(&format!("mkdir /tmp/once && exec nc -lk -p {PORT} -e cat")).map(str::to_owned).into());
        once
    };
    let mut client = trial.client(&trial.install(&version("first")).await?).await?;
    let (next, naming) = (version("second"), Pause::after(1));
    let docker = trial.cut(&naming.point, Call::is_rename)?;
    let mut replacing = pin!(docker.install(&next));
    timeout(4 * ENDING, naming.during(&mut replacing)).await??.resume();
    let using = async {
        assert!(timeout(Duration::from_secs(1), client.read(&mut [0])).await.is_err(), "the predecessor left its client");
        echoed(&mut client).await?;
        drop(client);
        Outcome::Ok(())
    };
    let ended = tokio::join!(timeout(4 * ENDING, replacing), timeout(ENDING, using));
    assert_matches!(ended, (Ok(Ok(_)), Ok(Ok(()))), "the replacement, and the client of its predecessor");
    assert_eq!(trial.held().await?, trial.serving(&["second"]));
    Ok(())
}
