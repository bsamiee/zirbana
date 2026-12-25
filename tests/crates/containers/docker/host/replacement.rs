use core::assert_matches;
use core::net::Ipv4Addr;
use core::pin::pin;
use core::slice::from_ref;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use bollard::models::{ContainerInspectResponse, Mount, MountType};
use futures::{Stream, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Probe;
use zirbana_docker::containers::{id_of, is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ConflictOwner, ContainerSpec, Docker, DockerError, Project};
use zirbana_faults::{Fault, Line};

use crate::{BOUND, ENDING, ORDERS, Outcome, PORT, STORED, at_each_write, changes, check, cut, echoed, echoing, engine, orders, port, project, refusal, shell, shown, stated, until_killed};

// --- [FIXTURES] ------------------------------------------------------------------------

const BESIDE: &[&str] = &["web"];
const IN_TURN: &[&str] = &["web", "store"];
const ALONE: &[&str] = &["store"];
const REVISION: &str = "/settings/revision";
const SCRATCH: &str = "/scratch/orders";

type Held = Vec<(Option<&'static str>, String, bool)>;

struct Trial {
    engine: Docker,
    project: Project,
    home: TempDir,
    names: &'static [&'static str],
    drain: Duration = Duration::ZERO,
    retention: Retention = Retention::Remove,
    removes_itself: bool = false,
}

impl Trial {
    fn new(names: &'static [&'static str]) -> Outcome<Self> { Ok(Self { engine: engine()?, project: project("replacement")?, home: TempDir::new_in("/tmp")?, names, .. }) }

    fn specs(&self, revision: &str) -> Outcome<Vec<ContainerSpec>> {
        let (network, volume) = (self.project.network().name, self.project.container_name("data"));
        let spec = |name: &str| {
            let stored = (name == "store").then(|| json!({ "Type": "volume", "Source": volume, "Target": "/data" }));
            let mounts = stored.into_iter().chain(self.removes_itself.then(|| json!({ "Type": "volume", "Target": "/scratch/" }))).collect::<Vec<_>>();
            let body = json!({
                "Env": [format!("REVISION={revision}")],
                "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): { "Aliases": [name] } } },
                "HostConfig": {
                    "Mounts": mounts,
                    "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] },
                    "AutoRemove": self.removes_itself,
                    "RestartPolicy": { "Name": if self.removes_itself { "no" } else { "unless-stopped" } }
                }
            });
            let probe = Probe { check: Some(check(&format!("nc -z 127.0.0.1 {PORT}"))), within: ENDING, .. };
            let uploads = self.removes_itself.then(|| Upload { path: REVISION.to_owned(), bytes: revision.as_bytes().to_vec().into(), .. }).into_iter().collect();
            Outcome::Ok(ContainerSpec { probe, uploads, drain: self.drain, retention: self.retention, ..stated(echoing(&self.project, name), &body)? })
        };
        self.names.iter().map(|name| spec(name)).collect()
    }

    async fn apply(&self, docker: &Docker, specs: &[ContainerSpec], serving: BTreeSet<String>) -> Result<(), NEVec<DockerError>> {
        let observed = Observation { serving, ..docker.observe_project(&self.project, BOUND).await? };
        docker.apply_plan(&self.project, Plan::new(&self.project, &[], NEVec::try_from_slice(specs).as_slice(), &observed)?, BOUND).await.map(drop)
    }

    async fn converge(&self, docker: &Docker, revision: &str) -> Outcome<()> { Box::pin(self.apply(docker, &self.specs(revision)?, BTreeSet::new())).await.map_err(shown) }

    async fn recover(&self) -> Outcome<()> { self.engine.recover_replacements(&self.project, |_| true).await.map_err(shown) }

    async fn containers(&self) -> Outcome<Vec<ContainerInspectResponse>> { Ok(self.engine.observe_project(&self.project, BOUND).await.map_err(shown)?.containers) }

    async fn held(&self) -> Outcome<Held> {
        let service = |held: &ContainerInspectResponse| self.names.iter().copied().find(|name| name_of(held) == Some(self.project.container_name(name).as_str()));
        let answers = |held: &ContainerInspectResponse| {
            let joined = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&self.project.network().name));
            is_running(held) && joined.and_then(|endpoint| endpoint.aliases.as_deref()).unwrap_or_default().iter().any(|alias| self.names.contains(&alias.as_str()))
        };
        Ok(self.containers().await?.iter().map(|held| (service(held), revision(held).to_owned(), answers(held))).sorted().collect())
    }

    fn serving(&self, revision: &str, aside: &[(&str, bool)]) -> Held {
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

    async fn interrupted(&self, line: &Arc<Line>) -> Outcome<Held> {
        self.converge(&self.engine, "first").await?;
        if self.names == IN_TURN {
            self.engine.upload(&self.project.container_name("store"), &[orders()]).await?;
        }
        let (docker, _wire) = cut(self.home.path(), line)?;
        drop(until_killed(line, self.converge(&docker, "second")).await?);
        if line.lives() {
            docker.finished().await;
        }
        self.held().await
    }

    async fn settles(&self, line: &Line) -> Outcome<()> {
        self.converge(&self.engine, "second").await.map_err(|failure| format!("the next run: {failure}"))?;
        assert_eq!(self.held().await?, self.serving("second", &[]), "the next run after {line}");
        if self.names == IN_TURN {
            assert_eq!(self.engine.read_file(&self.project.namespace, &self.project.container_name("store"), STORED, Limits { .. }).await?.as_deref(), Some(ORDERS), "the volume after {line}");
        }
        Ok(())
    }

    async fn stays(&self, line: &Line) -> Outcome<()> {
        let (refusing, _wire) = cut(self.home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
        self.converge(&refusing, "second").await.map_err(|failure| format!("a run that has nothing to do writes after {line}: {failure}").into())
    }

    async fn kept(&self) -> Outcome<[String; 2]> {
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

#[rstest]
#[case::unanswered(IN_TURN, Fault::Unanswered, false, false)]
#[case::dropped_and_recovered(IN_TURN, Fault::Dropped, true, false)]
#[case::killed_and_no_longer_ready(BESIDE, Fault::KilledAfter, false, true)]
#[case::killed_and_recovered_though_no_longer_ready(IN_TURN, Fault::KilledAfter, true, true)]
#[tokio::test]
async fn a_replacement_cut_at_any_write_is_finished_by_the_next_run(#[case] names: &'static [&'static str], #[case] fault: Fault, #[case] recovers: bool, #[case] stops: bool) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial::new(names)?;
        let left = trial.interrupted(line).await?;
        assert!(names == IN_TURN || left.iter().any(|(.., running)| *running), "nothing serves after {line}: {left:?}");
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
        trial.settles(line).await?;
        if stops { Ok(()) } else { trial.stays(line).await }
    };
    at_each_write(fault, trial).await
}

#[rstest]
#[tokio::test]
async fn a_container_that_removes_itself_never_goes_without_a_successor(
    #[values(BESIDE, ALONE)] names: &'static [&'static str],
    #[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault,
) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial { removes_itself: true, ..Trial::new(names)? };
        let left = trial.interrupted(line).await?;
        trial.recover().await?;
        let recovered = trial.held().await?;
        assert!(["first", "second"].map(|version| trial.serving(version, &[])).contains(&recovered), "recovery after {line} turned {left:?} into {recovered:?}");
        trial.settles(line).await
    };
    at_each_write(fault, trial).await
}

#[tokio::test]
async fn a_container_that_removes_itself_comes_back_with_the_file_it_mounts_where_its_successor_uploads_one() -> Outcome<()> {
    let trial = Trial { removes_itself: true, ..Trial::new(ALONE)? };
    let (mut first, mut second) = (trial.specs("first")?, trial.specs("second")?);
    let stated = trial.home.path().join("revision");
    fs_err::write(&stated, "stated")?;
    for spec in &mut first {
        spec.uploads.clear();
        let mount = Mount { typ: Some(MountType::BIND), source: stated.to_str().map(str::to_owned), target: Some(REVISION.to_owned()), ..Mount::default() };
        spec.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
    }
    for spec in &mut second {
        spec.probe = Probe { check: Some(check("false")), within: Duration::from_secs(2), .. };
    }
    trial.apply(&trial.engine, &first, BTreeSet::new()).await.map_err(shown)?;
    assert_matches!(refusal(trial.apply(&trial.engine, &second, BTreeSet::new()).await)?, DockerError::NotReady { .. });
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    assert_eq!(fs_err::read_to_string(&stated)?, "stated");
    Ok(())
}

#[tokio::test]
async fn a_successor_stays_though_its_predecessor_ends_while_it_starts() -> Outcome<()> {
    let trial = Trial { removes_itself: true, ..Trial::new(BESIDE)? };
    trial.converge(&trial.engine, "first").await?;
    let web = trial.project.container_name("web");
    let mut specs = trial.specs("second")?;
    for spec in &mut specs {
        spec.probe.check = Some(check("test -e /tmp/ready"));
    }
    let mut starts = pin!(changes(&trial.engine, &trial.project, &["start"]));
    let ending = async {
        let successor = trial.successor(&mut starts).await?;
        trial.engine.stop(&web).await?;
        Outcome::Ok(trial.engine.output(id_of(&successor)?, shell("touch /tmp/ready")).await?)
    };
    let (replaced, ended) = tokio::join!(trial.apply(&trial.engine, &specs, BTreeSet::new()), ending);
    ended?;
    replaced.map_err(shown)?;
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[tokio::test]
async fn a_successor_whose_address_changes_runs_its_start_command_once() -> Outcome<()> {
    let trial = Trial::new(BESIDE)?;
    let (gate, opened) = (trial.home.path().join("gate"), trial.home.path().join("gate/open"));
    fs_err::create_dir(&gate)?;
    fs_err::write(&opened, "")?;
    let once = |revision: &str| {
        let mut spec = trial.specs(revision)?.pop().ok_or("a trial has a container")?;
        spec.body.entrypoint = Some(["sh", "-c", &format!("mkdir /tmp/once && exec nc -lk -p {PORT} -e cat")].map(str::to_owned).into());
        spec.probe.check = Some(check("test -e /gate/open"));
        let mount = Mount { typ: Some(MountType::BIND), source: gate.to_str().map(str::to_owned), target: Some("/gate".to_owned()), read_only: Some(true), ..Mount::default() };
        spec.body.host_config.get_or_insert_default().mounts.get_or_insert_default().push(mount);
        Outcome::Ok(spec)
    };
    let network = trial.project.network().name;
    let address = |held: &ContainerInspectResponse| held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&network)?.ip_address.clone());
    let joining = json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } } });
    let neighbor = trial.engine.converge(&stated(echoing(&trial.project, "neighbor"), &joining)?).await.map_err(shown)?;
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
async fn a_run_waits_for_the_replacement_an_earlier_one_was_dropped_from() -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial::new(IN_TURN)?;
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
async fn a_kept_predecessor_stays_until_its_handover_ends_as_asked_though_it_is_cut_at_any_write(#[case] handover: Handover, #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial { retention: Retention::Keep, ..Trial::new(BESIDE)? };
        let [first, second] = trial.kept().await?;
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
#[case::beside(BESIDE, false)]
#[case::in_turn(IN_TURN, false)]
#[case::beside_one_that_removes_itself(BESIDE, true)]
#[case::after_one_that_removes_itself(ALONE, true)]
#[tokio::test]
async fn candidates_that_never_become_ready_leave_their_predecessors_serving(#[case] names: &'static [&'static str], #[case] removes_itself: bool) -> Outcome<()> {
    let trial = Trial { removes_itself, ..Trial::new(names)? };
    trial.converge(&trial.engine, "first").await?;
    let mut specs = trial.specs("second")?;
    let last = specs.last_mut().ok_or("a trial has a container")?;
    last.probe = Probe { check: Some(check("false")), within: Duration::from_secs(2), .. };
    let unready = last.name.clone();
    if removes_itself {
        trial.engine.upload(&unready, &[Upload { path: SCRATCH.to_owned(), ..orders() }]).await?;
    }
    let refused = refusal(trial.apply(&trial.engine, &specs, BTreeSet::new()).await)?;
    assert_matches!(refused, DockerError::NotReady { name, .. } if name == unready);
    assert_eq!(trial.held().await?, trial.serving("first", &[]));
    if removes_itself {
        for (path, content) in [(REVISION, b"first".as_slice()), (SCRATCH, ORDERS)] {
            assert_eq!(trial.engine.read_file(&trial.project.namespace, &unready, path, Limits { .. }).await?.as_deref(), Some(content), "{path} of the earlier version");
        }
    }
    let (refusing, _wire) = cut(trial.home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
    trial.converge(&refusing, "first").await.map_err(|failure| format!("a run that has nothing to do writes: {failure}"))?;
    trial.converge(&trial.engine, "second").await?;
    assert_eq!(trial.held().await?, trial.serving("second", &[]));
    Ok(())
}

#[rstest]
#[case::the_current_one(&[1], "third", &[("first", false), ("second", true)])]
#[case::the_previous_one(&[0], "third", &[("first", true)])]
#[case::both(&[0, 1], "second", &[("first", true)])]
#[tokio::test]
async fn a_version_that_clients_use_outlives_the_next_replacement(#[case] used: &[usize], #[case] serving: &str, #[case] aside: &[(&str, bool)]) -> Outcome<()> {
    let trial = Trial { retention: Retention::Keep, ..Trial::new(BESIDE)? };
    let ids = trial.kept().await?;
    let replaced = trial.apply(&trial.engine, &trial.specs("third")?, used.iter().filter_map(|&index| ids.get(index).cloned()).collect()).await;
    let is_serving = |failure: &DockerError| matches!(failure, DockerError::Conflict(conflicts) if conflicts.first().owner == ConflictOwner::Serving);
    assert_eq!(replaced.as_ref().err().map(|failures| failures.iter().all(is_serving)), (serving == "second").then_some(true), "{replaced:?}");
    assert_eq!(trial.held().await?, trial.serving(serving, aside));
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_first_member_replaces_the_kept_versions_of_the_whole_set() -> Outcome<()> {
    let trial = Trial { retention: Retention::Keep, ..Trial::new(IN_TURN)? };
    trial.kept().await?;
    let changed = trial.specs("third")?.into_iter().take(1).chain(trial.specs("second")?.into_iter().skip(1)).map(|spec| ContainerSpec { retention: Retention::Remove, ..spec });
    trial.apply(&trial.engine, &changed.collect::<Vec<_>>(), BTreeSet::new()).await.map_err(shown)?;
    assert_eq!(trial.held().await?, [(Some("store"), "second".to_owned(), true), (Some("web"), "third".to_owned(), true)]);
    Ok(())
}

#[rstest]
#[case::until_they_close(ENDING * 20, true)]
#[case::until_the_drain_ends(Duration::from_secs(1), false)]
#[tokio::test]
async fn a_predecessor_serves_the_connections_it_accepted(#[case] drain: Duration, #[case] closes: bool) -> Outcome<()> {
    let trial = Trial { drain, ..Trial::new(BESIDE)? };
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
#[case::keeping(BESIDE, Retention::Keep)]
#[case::in_turn(IN_TURN, Retention::Remove)]
#[tokio::test]
async fn a_replacement_held_at_any_write_touches_nothing_another_one_installed_meanwhile(#[case] names: &'static [&'static str], #[case] retention: Retention) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial { retention, ..Trial::new(names)? };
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
