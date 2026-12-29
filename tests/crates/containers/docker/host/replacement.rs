use core::{assert_matches, net::Ipv4Addr, num::NonZero, pin::pin, slice::from_ref, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use bollard::models::{ContainerInspectResponse, Mount, MountType};
use futures::{Stream, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::{io::AsyncReadExt, net::TcpStream, time::timeout};
use zirbana_docker::containers::ports::{PublishedPort, publish};
use zirbana_docker::containers::{id_of, is_running, name_of};
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ConflictOwner, ContainerSpec, Docker, DockerError, Host, NotReady, Project};
use zirbana_docker::{containers::exec::Limits, containers::files::Upload, containers::health::Probe};
use zirbana_docker::{projects::Observation, projects::plan::Plan};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Fault, Line, wire};

use super::{BOUND, ENDING, ORDERS, Outcome, PORT, STORED, at_each_write, changes, check, cut, echoed, echoing, engine, orders, port, project, refusal, shell, shown, until_killed, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const WEB: &[&str] = &["web"];
const WEB_AND_STORE: &[&str] = &["web", "store"];
const STORE: &[&str] = &["store"];
const REVISION: &str = "/settings/revision";
const SCRATCH: &str = "/scratch/orders";
const WRITTEN: &str = "/settings/written";

struct Deployment {
    engine: Docker,
    project: Project,
    home: TempDir,
    names: &'static [&'static str],
    drain: Duration = Duration::ZERO,
    retention: Retention = Retention::Remove,
    auto_remove: bool = false,
}

impl Deployment {
    fn new(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { engine: engine()?, project: project("replacement")?, home: TempDir::new_in("/tmp")?, names, .. }) }

    fn spec(&self, name: &str, revision: &str) -> Outcome<ContainerSpec> {
        let data = (name == "store").then(|| json!({ "Type": "volume", "Source": self.project.container_name("data"), "Target": "/data" }));
        let scratch = self.auto_remove.then(|| json!({ "Type": "volume", "Target": "/scratch/" }));
        let body = json!({
            "Env": [format!("REVISION={revision}")],
            "NetworkingConfig": { "EndpointsConfig": { (self.project.network().name): { "Aliases": [name] } } },
            "HostConfig": {
                "Mounts": data.into_iter().chain(scratch).collect::<Vec<_>>(),
                "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] },
                "AutoRemove": self.auto_remove,
                "RestartPolicy": { "Name": if self.auto_remove { "no" } else { "unless-stopped" } }
            }
        });
        let probe = Probe { check: Some(check(&format!("nc -z 127.0.0.1 {PORT}"))), within: ENDING, .. };
        let uploads = self.auto_remove.then(|| Upload { path: REVISION.to_owned(), bytes: revision.as_bytes().to_vec().into(), .. }).into_iter().collect();
        Ok(ContainerSpec { probe, uploads, drain: self.drain, retention: self.retention, ..with_settings(echoing(&self.project, name), body)? })
    }

    fn specs(&self, revision: &str) -> Outcome<Vec<ContainerSpec>> { self.names.iter().map(|name| self.spec(name, revision)).collect() }

    async fn apply(&self, docker: &Docker, specs: &[ContainerSpec], serving: BTreeSet<String>) -> Result<(), NEVec<DockerError>> {
        let observed = Observation { serving, ..docker.observe_project(&self.project, BOUND).await? };
        docker.apply_plan(&self.project, Plan::new(&self.project, &[], NEVec::try_from_slice(specs).as_slice(), &observed)?, BOUND).await.map(drop)
    }

    async fn converge(&self, docker: &Docker, revision: &str) -> Outcome<()> { Box::pin(self.apply(docker, &self.specs(revision)?, BTreeSet::new())).await.map_err(shown) }

    async fn recover(&self) -> Outcome<()> { self.engine.recover_replacements(&self.project, |_| true).await.map_err(shown) }

    async fn containers(&self) -> Outcome<Vec<ContainerInspectResponse>> { Ok(self.engine.observe_project(&self.project, BOUND).await.map_err(shown)?.containers) }

    async fn held(&self) -> Outcome<Vec<(Option<&'static str>, String, bool)>> {
        let network = self.project.network().name;
        let service = |held: &ContainerInspectResponse| self.names.iter().copied().find(|name| name_of(held) == Some(self.project.container_name(name).as_str()));
        let answers = |held: &ContainerInspectResponse| {
            let aliases = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.aliases.as_deref());
            is_running(held) && aliases.into_iter().flatten().any(|alias| self.names.contains(&alias.as_str()))
        };
        Ok(self.containers().await?.iter().map(|held| (service(held), revision(held).to_owned(), answers(held))).sorted().collect())
    }

    fn serving(&self, revision: &str, aside: &[(&str, bool)]) -> Vec<(Option<&'static str>, String, bool)> {
        let aside = aside.iter().map(|&(earlier, running)| (None, earlier.to_owned(), running));
        aside.chain(self.names.iter().map(|&name| (Some(name), revision.to_owned(), true))).sorted().collect()
    }

    async fn successor(&self, starts: &mut (impl Stream<Item = Result<(String, String), bollard::errors::Error>> + Unpin)) -> Outcome<ContainerInspectResponse> {
        loop {
            let (_, started) = starts.try_next().await?.ok_or("Docker ended its events")?;
            if let Some(held) = self.engine.container(&started).await?.filter(|held| revision(held) == "second") {
                break Ok(held);
            }
        }
    }

    async fn interrupted(&self, line: &Arc<Line>) -> Outcome<Vec<(Option<&'static str>, String, bool)>> {
        self.converge(&self.engine, "first").await?;
        if self.names == WEB_AND_STORE {
            self.engine.upload(&self.project.container_name("store"), &[orders()]).await?;
        }
        let (docker, _wire) = cut(self.home.path(), line)?;
        drop(until_killed(line, self.converge(&docker, "second")).await?);
        if line.lives() {
            docker.finished().await;
        }
        self.held().await
    }

    async fn retry(&self, line: &Line) -> Outcome<()> {
        self.converge(&self.engine, "second").await.map_err(|failure| format!("the next run: {failure}"))?;
        assert_eq!(self.held().await?, self.serving("second", &[]), "the next run after {line}");
        if self.names == WEB_AND_STORE {
            assert_eq!(self.engine.read_file(&self.project.namespace, &self.project.container_name("store"), STORED, Limits { .. }).await?.as_deref(), Some(ORDERS), "the volume after {line}");
        }
        Ok(())
    }

    async fn converge_without_writes(&self, revision: &str) -> Outcome<()> {
        let (refusing, _wire) = cut(self.home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
        self.converge(&refusing, revision).await
    }

    async fn install_pair(&self) -> Outcome<[String; 2]> {
        let web = async || Outcome::Ok(self.engine.container(&self.project.container_name("web")).await?.and_then(|held| held.id).ok_or("nothing is named web")?);
        self.converge(&self.engine, "first").await?;
        let first = web().await?;
        self.converge(&self.engine, "second").await?;
        Ok([first, web().await?])
    }
}

fn revision(held: &ContainerInspectResponse) -> &str {
    let environment = held.config.as_ref().and_then(|config| config.env.as_deref()).unwrap_or_default();
    environment.iter().find_map(|entry| entry.strip_prefix("REVISION=")).unwrap_or_default()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[rstest]
#[case::unanswered(WEB_AND_STORE, Fault::Unanswered, false, false)]
#[case::dropped_and_recovered(WEB_AND_STORE, Fault::Dropped, true, false)]
#[case::killed_and_no_longer_ready(WEB, Fault::KilledAfter, false, true)]
#[case::killed_and_recovered_though_no_longer_ready(WEB_AND_STORE, Fault::KilledAfter, true, true)]
#[tokio::test]
async fn retry_completes_a_replacement_interrupted_at_any_write(#[case] names: &'static [&'static str], #[case] fault: Fault, #[case] recovers: bool, #[case] stops: bool) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment::new(names)?;
        let left = trial.interrupted(line).await?;
        assert!(names == WEB_AND_STORE || left.iter().any(|(.., running)| *running), "nothing serves after {line}: {left:?}");
        for held in trial.containers().await?.iter().filter(|held| stops && revision(held) == "second") {
            trial.engine.stop(id_of(held)?).await?;
        }
        if recovers {
            trial.recover().await?;
            let recovered = trial.held().await?;
            let only_goes_forward = stops && left.iter().filter(|(_, held, _)| held == "first").count() < names.len();
            let has_each_name = recovered.iter().map(|(name, ..)| *name).eq(trial.serving("second", &[]).iter().map(|(name, ..)| *name));
            let is_whole = ["first", "second"].map(|version| trial.serving(version, &[])).contains(&recovered) || only_goes_forward && has_each_name;
            assert!(is_whole, "recovery after {line} turned {left:?} into {recovered:?}");
        }
        trial.retry(line).await?;
        if stops { Ok(()) } else { trial.converge_without_writes("second").await.map_err(|failure| format!("unexpected write after {line}: {failure}").into()) }
    };
    at_each_write(fault, trial).await
}

#[rstest]
#[tokio::test]
async fn recovery_keeps_one_revision_serving_after_auto_removal(#[values(WEB, STORE)] names: &'static [&'static str], #[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment { auto_remove: true, ..Deployment::new(names)? };
        let left = trial.interrupted(line).await?;
        trial.recover().await?;
        let recovered = trial.held().await?;
        assert!(["first", "second"].map(|version| trial.serving(version, &[])).contains(&recovered), "recovery after {line} turned {left:?} into {recovered:?}");
        trial.retry(line).await
    };
    at_each_write(fault, trial).await
}

#[rstest]
#[case::beside(WEB, false)]
#[case::in_turn(WEB_AND_STORE, false)]
#[case::in_turn_and_removing_itself(STORE, true)]
#[tokio::test]
async fn recovery_returns_to_the_earlier_versions_after_a_failed_replacement_stopped_at_any_write(
    #[case] names: &'static [&'static str],
    #[case] auto_remove: bool,
    #[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault,
) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment { auto_remove, ..Deployment::new(names)? };
        trial.converge(&trial.engine, "first").await?;
        let mut specs = trial.specs("second")?;
        specs.last_mut().ok_or("a trial has a container")?.probe = Probe { check: Some(check("false")), within: Duration::from_secs(1), .. };
        let (docker, _wire) = cut(trial.home.path(), line)?;
        drop(until_killed(line, trial.apply(&docker, &specs, BTreeSet::new())).await?);
        if line.lives() {
            docker.finished().await;
        }
        let left = trial.held().await?;
        trial.recover().await?;
        assert_eq!(trial.held().await?, trial.serving("first", &[]), "recovery after {line} from {left:?}");
        Ok(())
    };
    at_each_write(fault, trial).await
}

#[tokio::test]
async fn a_rollback_of_a_kept_set_goes_on_after_any_interrupted_write() -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment { retention: Retention::Keep, ..Deployment::new(WEB_AND_STORE)? };
        let [_, second] = trial.install_pair().await?;
        let (docker, _wire) = cut(trial.home.path(), line)?;
        drop(until_killed(line, docker.settle(&trial.project, &second, Handover::RollBack)).await?);
        trial.recover().await?;
        assert_eq!(trial.held().await?, trial.serving("first", &[]), "recovery after {line}");
        Ok(())
    };
    at_each_write(Fault::KilledAfter, trial).await
}

#[tokio::test]
async fn rollback_restores_the_bind_mount_at_the_failed_upload_path() -> Outcome<()> {
    let trial = Deployment { auto_remove: true, ..Deployment::new(STORE)? };
    let source = trial.home.path().join("revision");
    fs_err::write(&source, "stated")?;
    let mount = Mount { typ: Some(MountType::BIND), source: source.to_str().map(str::to_owned), target: Some(REVISION.to_owned()), ..Mount::default() };
    let mut first = ContainerSpec { uploads: Vec::new(), ..trial.spec("store", "first")? };
    first.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
    let second = ContainerSpec { probe: Probe { check: Some(check("false")), within: Duration::from_secs(2), .. }, ..trial.spec("store", "second")? };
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
        Outcome::Ok(trial.engine.output(id_of(&successor)?, shell("touch /tmp/ready")).await?)
    };
    let (replaced, ended) = tokio::join!(trial.apply(&trial.engine, from_ref(&candidate), BTreeSet::new()), ending);
    ended?;
    replaced.map_err(shown)?;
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
    let unready = trial.specs("second")?.into_iter().map(|spec| ContainerSpec { probe: Probe { check: Some(check("false")), within: ENDING, .. }, ..spec }).collect::<Vec<_>>();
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
    let address = |held: &ContainerInspectResponse| held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.ip_address.clone());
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
    let (replaced, started) = tokio::join!(trial.engine.converge(&second), timeout(ENDING, leaving));
    let (started, serving) = (started??, replaced.map_err(shown)?);
    let now = trial.engine.container(&serving).await?.ok_or("the successor is gone")?;
    assert_eq!(
        (now.id == started.id, address(&now) == address(&started), trial.held().await?),
        (true, false, trial.serving("second", &[])),
        "the container that started serves under the address its lower neighbor left"
    );
    Ok(())
}

#[tokio::test]
async fn a_plan_made_before_its_containers_went_away_replaces_one_and_keeps_the_other_removed() -> Outcome<()> {
    let trial = Deployment::new(WEB_AND_STORE)?;
    trial.converge(&trial.engine, "first").await?;
    let observed = trial.engine.observe_project(&trial.project, BOUND).await.map_err(shown)?;
    let plan = Plan::new(&trial.project, &[trial.spec("web", "second")?], &[], &observed)?;
    for held in &observed.containers {
        trial.engine.remove(id_of(held)?).await?;
    }
    trial.engine.apply_plan(&trial.project, plan, BOUND).await.map_err(shown)?;
    assert_eq!(trial.held().await?, [(Some("web"), "second".to_owned(), true)]);
    Ok(())
}

// --- [HANDOVER]

#[tokio::test]
async fn a_successor_that_exits_before_automatic_restart_keeps_its_predecessor_serving() -> Outcome<()> {
    let trial = Deployment::new(WEB)?;
    trial.converge(&trial.engine, "first").await?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    let socket = trial.home.path().join("engine");
    let _wire = wire::http(&socket, engine_socket()?, &line, |_, uri| uri.path().ends_with("/update"))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let next = trial.spec("web", "second")?;
    let mut replacing = pin!(docker.converge(&next));
    assert_matches!(timeout(ENDING, line.until_killed(&mut replacing)).await?, None);
    let containers = trial.containers().await?;
    let successor = containers.iter().find(|held| revision(held) == "second").ok_or("missing successor")?;
    let id = id_of(successor)?;
    trial.engine.kill(id).await?;
    let exit = timeout(ENDING, trial.engine.wait_exit(id, None)).await??;
    line.release();
    assert_matches!(refusal(replacing.await)?, DockerError::NotReady { reason: NotReady::Failed { status, .. }, .. } if status == exit.status);
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    Ok(())
}

#[tokio::test]
async fn a_new_deployment_waits_for_a_cancelled_replacement() -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment::new(WEB_AND_STORE)?;
        trial.converge(&trial.engine, "first").await?;
        let (docker, _wire) = cut(trial.home.path(), line)?;
        drop(until_killed(line, trial.converge(&docker, "second")).await?);
        let web = trial.project.container_name("web");
        let (observed, replaced, predecessors) =
            tokio::join!(trial.engine.observe_project(&trial.project, BOUND), trial.engine.replacements(&trial.project), trial.engine.predecessors(&trial.project, &web));
        assert_eq!((observed.map_err(shown)?.replacing(&trial.project), replaced?, predecessors?), Default::default(), "the next run saw a replacement under way after {line}");
        trial.converge(&trial.engine, "third").await.map_err(|failure| format!("the next run after {line}: {failure}"))?;
        assert_eq!(trial.held().await?, trial.serving("third", &[]), "the next run after {line}");
        Ok(())
    };
    at_each_write(Fault::Dropped, trial).await
}

#[rstest]
#[case::rolled_back(Handover::RollBack, "first", &[])]
#[case::completed(Handover::Complete, "second", &[])]
#[case::archived(Handover::Archive, "second", &[("first", true)])]
#[tokio::test]
async fn retry_finishes_the_requested_handover_after_any_interrupted_write(#[case] handover: Handover, #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment { retention: Retention::Keep, ..Deployment::new(WEB)? };
        let [first, second] = trial.install_pair().await?;
        trial.recover().await?;
        assert_eq!(trial.engine.predecessors(&trial.project, &second).await?, from_ref(&first), "recovery leaves a kept predecessor");
        let listed = trial.engine.project_containers(&trial.project).await?;
        assert_eq!(listed.into_iter().filter(|held| trial.project.runs_currently(held)).filter_map(|held| held.id).collect::<Vec<_>>(), from_ref(&second), "a predecessor is not the current version");
        let (docker, _wire) = cut(trial.home.path(), line)?;
        drop(until_killed(line, docker.settle(&trial.project, &second, handover)).await?);
        trial.engine.settle(&trial.project, &second, handover).await.map_err(shown)?;
        if handover == Handover::Archive {
            trial.engine.launch(&first).await?;
        }
        assert_eq!(trial.held().await?, trial.serving(serving, aside), "{handover:?} after {line}");
        Ok(())
    };
    at_each_write(Fault::KilledAfter, trial).await
}

#[rstest]
#[case::stateless(WEB, false)]
#[case::ordered_set(WEB_AND_STORE, false)]
#[case::auto_remove_stateless(WEB, true)]
#[case::auto_remove_with_volume(STORE, true)]
#[tokio::test]
async fn candidates_that_never_become_ready_leave_their_predecessors_serving(#[case] names: &'static [&'static str], #[case] auto_remove: bool) -> Outcome<()> {
    let trial = Deployment { auto_remove, ..Deployment::new(names)? };
    trial.converge(&trial.engine, "first").await?;
    let mut specs = trial.specs("second")?;
    let last = specs.last_mut().ok_or("a trial has a container")?;
    last.probe = Probe { check: Some(check("false")), within: Duration::from_secs(2), .. };
    let unready = last.name.clone();
    if auto_remove {
        trial.engine.upload(&unready, &[SCRATCH, WRITTEN].map(|path| Upload { path: path.to_owned(), ..orders() })).await?;
    }
    let refused = refusal(trial.apply(&trial.engine, &specs, BTreeSet::new()).await)?;
    assert_matches!(refused, DockerError::NotReady { name, .. } if name == unready);
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    if auto_remove {
        for (path, content) in [(REVISION, b"first".as_slice()), (SCRATCH, ORDERS), (WRITTEN, ORDERS)] {
            assert_eq!(trial.engine.read_file(&trial.project.namespace, &unready, path, Limits { .. }).await?.as_deref(), Some(content), "{path} of the earlier version");
        }
    }
    trial.converge_without_writes("first").await?;
    trial.converge(&trial.engine, "second").await?;
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[tokio::test]
async fn a_port_nobody_chose_stays_with_its_container_over_a_restart() -> Outcome<()> {
    let trial = Deployment::new(WEB)?;
    let spec = trial.spec("web", "first")?;
    let id = trial.engine.converge(&spec).await.map_err(shown)?;
    let assigned = port(&trial.engine, &id).await?;
    trial.engine.stop(&id).await?;
    trial.engine.launch(&id).await?;
    assert_eq!(port(&trial.engine, &id).await?, assigned);
    assert_eq!(trial.engine.converge(&spec).await.map_err(shown)?, id, "the assigned number is no change of the container");
    Ok(())
}

#[tokio::test]
async fn a_predecessor_that_stopped_for_its_port_answers_to_its_alias_after_a_failed_successor() -> Outcome<()> {
    let trial = Deployment::new(WEB)?;
    let joining = json!({ "NetworkingConfig": { "EndpointsConfig": { (trial.project.network().name): {} } } });
    let neighbor = trial.engine.converge(&with_settings(echoing(&trial.project, "neighbor"), joining)?).await.map_err(shown)?;
    let first = trial.engine.converge(&trial.spec("web", "first")?).await.map_err(shown)?;
    let taken = PublishedPort::tcp(PORT, Ipv4Addr::LOCALHOST.into(), NonZero::new(port(&trial.engine, &first).await?));
    let mut second = ContainerSpec { probe: Probe { check: Some(check("false")), within: Duration::from_secs(2), .. }, ..trial.spec("web", "second")? };
    second.body.host_config.get_or_insert_default().port_bindings = Some(publish([taken]));
    assert_matches!(refusal(trial.engine.converge(&second).await)?, DockerError::NotReady { name, .. } if name == second.name);
    assert_eq!(trial.held().await?, [(None, String::new(), false), (Some("web"), "first".to_owned(), true)], "the first version runs again");
    trial.engine.output(&neighbor, shell(&format!("nc -z web {PORT}"))).await.map_err(|failure| format!("`web` runs and its neighbor cannot reach it by name: {failure:?}"))?;
    Ok(())
}

// --- [RETENTION]

#[rstest]
#[case::current(&[1], "third", &[("first", false), ("second", true)])]
#[case::previous(&[0], "third", &[("first", true)])]
#[case::both(&[0, 1], "second", &[("first", true)])]
#[tokio::test]
async fn replacement_preserves_revisions_in_use_by_clients(#[case] used: &[usize], #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = Deployment { retention: Retention::Keep, ..Deployment::new(WEB)? };
    let ids = trial.install_pair().await?;
    let replaced = trial.apply(&trial.engine, &trial.specs("third")?, used.iter().filter_map(|&index| ids.get(index).cloned()).collect()).await;
    let is_serving = |failure: &DockerError| matches!(failure, DockerError::Conflict(conflicts) if conflicts.first().owner == ConflictOwner::Serving);
    assert_eq!(replaced.as_ref().err().map(|failures| failures.iter().all(is_serving)), (serving == "second").then_some(true), "{replaced:?}");
    assert_eq!(trial.held().await?, trial.serving(serving, aside));
    Ok(())
}

#[tokio::test]
async fn changing_the_first_member_replaces_all_retained_versions_in_the_set() -> Outcome<()> {
    let trial = Deployment { retention: Retention::Keep, ..Deployment::new(WEB_AND_STORE)? };
    trial.install_pair().await?;
    let changed = [trial.spec("web", "third")?, trial.spec("store", "second")?].map(|spec| ContainerSpec { retention: Retention::Remove, ..spec });
    trial.apply(&trial.engine, &changed, BTreeSet::new()).await.map_err(shown)?;
    assert_eq!(trial.held().await?, [(Some("store"), "second".to_owned(), true), (Some("web"), "third".to_owned(), true)]);
    Ok(())
}

#[rstest]
#[case::until_they_close(ENDING * 20, true)]
#[case::until_the_drain_ends(Duration::from_secs(1), false)]
#[tokio::test]
async fn a_predecessor_drains_existing_connections(#[case] drain: Duration, #[case] closes: bool) -> Outcome<()> {
    let trial = Deployment { drain, ..Deployment::new(WEB)? };
    trial.converge(&trial.engine, "first").await?;
    let web = trial.project.container_name("web");
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&trial.engine, &web).await?)).await?;
    echoed(&mut client).await?;
    let mut renames = pin!(changes(&trial.engine, &trial.project, &["rename"]));
    let using = async {
        while renames.try_next().await?.ok_or("Docker ended its events")?.1 != web {}
        if closes {
            assert!(timeout(Duration::from_secs(1), client.read(&mut [0])).await.is_err(), "the predecessor left its client");
        }
        echoed(&mut client).await?;
        Outcome::Ok((!closes).then_some(client))
    };
    let (replaced, used) = timeout(ENDING * 4, async { tokio::join!(trial.converge(&trial.engine, "second"), using) }).await?;
    replaced?;
    drop(used?);
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[rstest]
#[case::keeping(WEB, Retention::Keep)]
#[case::in_turn(WEB_AND_STORE, Retention::Remove)]
#[tokio::test]
async fn a_delayed_replacement_preserves_newer_deployments(#[case] names: &'static [&'static str], #[case] retention: Retention) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Deployment { retention, ..Deployment::new(names)? };
        trial.converge(&trial.engine, "first").await?;
        let (docker, _wire) = cut(trial.home.path(), line)?;
        let mut replacing = pin!(trial.converge(&docker, "second"));
        if line.until_killed(&mut replacing).await.is_some() {
            return Ok(());
        }
        let overtaking = async || trial.converge(&trial.engine, "third").await;
        if overtaking().await.is_err() {
            overtaking().await.map_err(|failure| format!("two runs beside {line}: {failure}"))?;
        }
        line.release();
        let ended = replacing.await;
        docker.finished().await;
        let standing = trial.held().await?;
        assert!(trial.serving("third", &[]).iter().all(|made| standing.contains(made)), "the replacement {line} ended with {ended:?} and left {standing:?}");
        trial.converge(&trial.engine, "fourth").await.map_err(|failure| format!("the next run after {line}: {failure}"))?;
        let settled = trial.held().await?;
        assert!(trial.serving("fourth", &[]).iter().all(|made| settled.contains(made)), "the next run after {line} leaves {settled:?}");
        Ok(())
    };
    at_each_write(Fault::Held, trial).await
}
