use core::assert_matches;
use core::convert::identity;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::EventsOptions;
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::published;
use zirbana_docker::containers::{id_of, is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ConflictOwner, ContainerSpec, Docker, DockerError, Label, Project};
use zirbana_faults::{Fault, Line};

use crate::{BOUND, ENDING, Outcome, PORT, cut, echoing, engine, project, shown, swept};

// --- [FIXTURES] ------------------------------------------------------------------------

const STORED: &str = "/data/orders";
const ORDERS: &[u8] = b"order 37";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Beside,
    InTurn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Converges,
    Recovers,
}

type Held = BTreeMap<String, (String, bool)>;

struct Trial {
    engine: Docker,
    project: Project,
    shape: Shape,
    home: TempDir,
}

impl Trial {
    fn new(shape: Shape) -> Outcome<Self> { Ok(Self { engine: engine()?, project: project("replacement")?, shape, home: TempDir::new_in("/tmp")? }) }

    const fn names(&self) -> &'static [&'static str] {
        match self.shape {
            Shape::Beside => &["web"],
            Shape::InTurn => &["web", "store"],
        }
    }

    fn spec(&self, name: &str, revision: &str) -> ContainerSpec {
        let endpoint = EndpointSettings { aliases: Some(vec![name.to_owned()]), ..EndpointSettings::default() };
        let volume = Mount { typ: Some(MountType::VOLUME), source: Some(self.project.container_name("data")), target: Some("/data".to_owned()), ..Mount::default() };
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
        let host = HostConfig {
            mounts: (name == "store").then(|| vec![volume]),
            port_bindings: Some(HashMap::from([(format!("{PORT}/tcp"), Some(vec![binding]))])),
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() }),
            ..HostConfig::default()
        };
        let mut spec = echoing(&self.project, name);
        spec.body.env = Some(vec![format!("REVISION={revision}")]);
        spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(self.project.network().name, endpoint)])) });
        spec.body.host_config = Some(host);
        ContainerSpec { probe: Probe { check: Some(Check::Command(nev!["nc".to_owned(), "-z".to_owned(), "127.0.0.1".to_owned(), PORT.to_string()])), within: ENDING }, ..spec }
    }

    async fn converge(&self, docker: &Docker, revision: &str, stated: impl Fn(ContainerSpec) -> ContainerSpec) -> Result<(), NEVec<DockerError>> {
        self.converge_serving(docker, revision, BTreeSet::new(), stated).await
    }

    async fn converge_serving(&self, docker: &Docker, revision: &str, serving: BTreeSet<String>, stated: impl Fn(ContainerSpec) -> ContainerSpec) -> Result<(), NEVec<DockerError>> {
        let set = NEVec::try_from_vec(self.names().iter().map(|name| stated(self.spec(name, revision))).collect());
        let observed = Observation { serving, ..docker.observe_project(&self.project, BOUND).await? };
        docker.apply_plan(&self.project, Plan::new(&self.project, &[], set.as_slice(), &observed)?, BOUND).await.map(drop)
    }

    async fn recover(&self) -> Outcome<()> { self.engine.recover_replacements(&self.project, |_| true).await.map_err(shown) }

    async fn held(&self) -> Outcome<Held> {
        let observed = self.engine.observe_project(&self.project, BOUND).await.map_err(shown)?;
        let revision = |held: &ContainerInspectResponse| held.config.as_ref()?.env.as_ref()?.iter().find_map(|entry| entry.strip_prefix("REVISION=")).map(str::to_owned);
        let serves = |held: &ContainerInspectResponse| {
            let endpoint = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(&self.project.network().name));
            is_running(held) && endpoint.and_then(|endpoint| endpoint.aliases.as_deref()).is_some_and(|aliases| self.names().iter().any(|name| aliases.iter().any(|alias| alias == name)))
        };
        Ok(observed.containers.iter().map(|held| (name_of(held).unwrap_or_default().to_owned(), (revision(held).unwrap_or_default(), serves(held)))).collect())
    }

    async fn id(&self, name: &str) -> Outcome<String> {
        let held = self.engine.container(&self.project.container_name(name)).await?.ok_or_else(|| format!("nothing is named {name}"))?;
        Ok(id_of(&held)?.to_owned())
    }

    fn serving(&self, revision: &str) -> Held { self.names().iter().map(|name| (self.project.container_name(name), (revision.to_owned(), true))).collect() }

    async fn settles(&self, line: &Line) -> Outcome<()> {
        self.converge(&self.engine, "second", identity).await.map_err(|failures| format!("the next run: {failures:?}"))?;
        assert_eq!(self.held().await?, self.serving("second"), "the next run after {line}");
        let (refusing, _wire) = cut(self.home.path(), &Arc::new(Line::new(Fault::Unsent, 0)))?;
        self.converge(&refusing, "second", identity).await.map_err(|failures| format!("a run that has nothing to do writes: {failures:?}"))?;
        if self.shape == Shape::InTurn {
            assert_eq!(self.engine.read_file(&self.project.container_name("store"), STORED, Limits { .. }).await?.as_deref(), Some(ORDERS), "the volume after {line}");
        }
        Ok(())
    }

    async fn interrupted(&self, line: &Arc<Line>) -> Outcome<Held> {
        self.converge(&self.engine, "first", identity).await.map_err(shown)?;
        if self.shape == Shape::InTurn {
            let orders = Upload { path: STORED.to_owned(), bytes: ORDERS.to_vec().into(), .. };
            self.engine.upload(&self.project.container_name("store"), &[orders]).await?;
        }
        let (docker, _wire) = cut(self.home.path(), line)?;
        drop(line.until_killed(Box::pin(self.converge(&docker, "second", identity))).await);
        if line.lives() {
            docker.finished().await;
        }
        self.held().await
    }

    async fn kept(&self) -> Outcome<[String; 2]> {
        self.converge(&self.engine, "first", identity).await.map_err(shown)?;
        let first = self.id("web").await?;
        self.converge(&self.engine, "second", keeping).await.map_err(shown)?;
        Ok([first, self.id("web").await?])
    }
}

fn keeping(spec: ContainerSpec) -> ContainerSpec { ContainerSpec { retention: Retention::Keep, ..spec } }

async fn echoed(client: &mut TcpStream) -> io::Result<()> {
    client.write_all(b"order").await?;
    let mut answer = [0; 5];
    client.read_exact(&mut answer).await?;
    (answer == *b"order").ok_or_else(|| io::Error::other(format!("the server answered {}", answer.escape_ascii())))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::killed_beside(Shape::Beside, Fault::KilledAfter, Next::Converges)]
#[case::killed_in_turn(Shape::InTurn, Fault::KilledAfter, Next::Recovers)]
#[case::dropped(Shape::Beside, Fault::Dropped, Next::Recovers)]
#[case::unanswered(Shape::Beside, Fault::Unanswered, Next::Converges)]
#[tokio::test]
async fn a_replacement_cut_at_any_write_is_finished_by_the_next_run(#[case] shape: Shape, #[case] fault: Fault, #[case] next: Next) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial::new(shape)?;
        let left = Box::pin(trial.interrupted(line)).await?;
        assert!(shape == Shape::InTurn || left.values().any(|(_, running)| *running), "nothing serves after {line}: {left:?}");
        if next == Next::Recovers {
            trial.recover().await?;
            let recovered = trial.held().await?;
            assert!(["first", "second"].map(|revision| trial.serving(revision)).contains(&recovered), "recovery after {line} leaves {recovered:?}");
        }
        trial.settles(line).await
    };
    swept(fault, async |line| Box::pin(trial(line)).await).await
}

#[rstest]
#[case::planned(Shape::Beside, Next::Converges)]
#[case::recovered(Shape::InTurn, Next::Recovers)]
#[tokio::test]
async fn a_replacement_whose_candidates_stopped_after_it_was_cut_keeps_every_name(#[case] shape: Shape, #[case] next: Next) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial::new(shape)?;
        let left = Box::pin(trial.interrupted(line)).await?;
        stream::iter(left.iter().filter(|(_, (revision, _))| revision == "second")).map(Ok).try_for_each(|(name, _)| trial.engine.stop(name)).await?;
        if next == Next::Recovers {
            trial.recover().await?;
            let recovered = trial.held().await?;
            let firsts = left.values().filter(|(revision, _)| revision == "first").count();
            let is_whole = if firsts == trial.names().len() { recovered == trial.serving("first") } else { recovered.keys().eq(trial.serving("second").keys()) };
            assert!(is_whole, "recovery after {line} turned {left:?} into {recovered:?}");
        }
        trial.settles(line).await
    };
    swept(Fault::KilledAfter, async |line| Box::pin(trial(line)).await).await
}

#[rstest]
#[case::rolled_back(Handover::RollBack)]
#[case::completed(Handover::Complete)]
#[case::archived(Handover::Archive)]
#[tokio::test]
async fn a_kept_predecessor_stays_until_its_handover_ends_as_asked_though_it_is_cut_at_any_write(#[case] handover: Handover) -> Outcome<()> {
    let trial = async |line: &Arc<Line>| {
        let trial = Trial::new(Shape::Beside)?;
        let ([first, _], web) = (trial.kept().await?, trial.project.container_name("web"));
        trial.recover().await?;
        assert_eq!(trial.engine.predecessors(&trial.project, &web).await?, core::slice::from_ref(&first), "recovery leaves a kept predecessor");
        let (docker, _wire) = cut(trial.home.path(), line)?;
        drop(line.until_killed(docker.settle(&trial.project, &web, handover)).await);
        trial.engine.settle(&trial.project, &web, handover).await.map_err(shown)?;
        let serving = trial.serving(if handover == Handover::RollBack { "first" } else { "second" });
        let archived = (handover == Handover::Archive).then(|| (format!("{}.retained.{first}", trial.project.namespace), ("first".to_owned(), false)));
        assert_eq!(trial.held().await?, serving.into_iter().chain(archived).collect(), "{handover:?} after {line}");
        Ok(())
    };
    swept(Fault::KilledAfter, async |line| Box::pin(trial(line)).await).await
}

#[tokio::test]
async fn a_change_of_the_first_member_replaces_the_kept_versions_of_the_whole_set() -> Outcome<()> {
    let trial = Trial::new(Shape::InTurn)?;
    trial.converge(&trial.engine, "first", identity).await.map_err(shown)?;
    trial.converge(&trial.engine, "second", keeping).await.map_err(shown)?;
    let third = trial.spec("web", "third").body.env;
    let changed = |spec: ContainerSpec| if spec.identity == "web" { ContainerSpec { body: ContainerCreateBody { env: third.clone(), ..spec.body }, ..spec } } else { spec };
    trial.converge(&trial.engine, "second", changed).await.map_err(shown)?;
    let serving = [("web", "third"), ("store", "second")].map(|(name, revision)| (trial.project.container_name(name), (revision.to_owned(), true)));
    assert_eq!(trial.held().await?, serving.into());
    Ok(())
}

#[tokio::test]
async fn an_archived_version_answers_to_its_names_once_it_starts_again() -> Outcome<()> {
    let trial = Trial::new(Shape::Beside)?;
    let [first, _] = trial.kept().await?;
    trial.engine.settle(&trial.project, &trial.project.container_name("web"), Handover::Archive).await.map_err(shown)?;
    trial.engine.launch(&first).await?;
    let networks = trial.engine.container(&first).await?.and_then(|held| held.network_settings?.networks).unwrap_or_default();
    let aliases = networks.into_values().filter_map(|endpoint| endpoint.aliases).flatten().collect::<Vec<_>>();
    assert!(aliases.iter().any(|alias| alias == "web"), "{aliases:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn candidates_that_never_become_ready_leave_their_predecessors_serving(#[values(Shape::Beside, Shape::InTurn)] shape: Shape) -> Outcome<()> {
    let trial = Trial::new(shape)?;
    trial.converge(&trial.engine, "first", identity).await.map_err(shown)?;
    let unready = |spec: ContainerSpec| match trial.names().last() {
        Some(last) if spec.identity == *last => ContainerSpec { probe: Probe { check: Some(Check::Command(nev!["false".to_owned()])), within: Duration::from_secs(2) }, ..spec },
        _ => spec,
    };
    let refused = trial.converge(&trial.engine, "second", unready).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::NotReady { name, .. }]) if trial.names().last().is_some_and(|last| *name == trial.project.container_name(last)));
    assert_eq!(trial.held().await?, trial.serving("first"));
    Ok(())
}

#[rstest]
#[case::the_current_version(&[1], &[("second", true), ("first", false)])]
#[case::the_previous_version(&[0], &[("first", true)])]
#[tokio::test]
async fn a_version_replaced_again_keeps_the_containers_clients_use(#[case] used: &[usize], #[case] kept: &[(&str, bool)]) -> Outcome<()> {
    let trial = Trial::new(Shape::Beside)?;
    let ids = trial.kept().await?;
    let serving = used.iter().filter_map(|&index| ids.get(index).cloned()).collect();
    trial.converge_serving(&trial.engine, "third", serving, keeping).await.map_err(shown)?;
    let mut held = trial.held().await?;
    assert_eq!(held.remove(&trial.project.container_name("web")), Some(("third".to_owned(), true)));
    assert_eq!(held.values().map(|(revision, running)| (revision.as_str(), *running)).collect::<BTreeSet<_>>(), kept.iter().copied().collect());
    Ok(())
}

#[tokio::test]
async fn nothing_replaces_a_version_while_clients_use_both_it_and_its_predecessor() -> Outcome<()> {
    let trial = Trial::new(Shape::Beside)?;
    let serving = trial.kept().await?.into();
    let before = trial.held().await?;
    let refused = trial.converge_serving(&trial.engine, "third", serving, keeping).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::Conflict(conflicts)]) if conflicts.first().owner == ConflictOwner::Serving);
    assert_eq!(trial.held().await?, before);
    Ok(())
}

#[rstest]
#[case::until_they_close(ENDING * 20, true)]
#[case::until_the_drain_ends(Duration::from_secs(1), false)]
#[tokio::test]
async fn a_predecessor_serves_the_connections_it_accepted(#[case] drain: Duration, #[case] closes: bool) -> Outcome<()> {
    let trial = Trial::new(Shape::Beside)?;
    trial.converge(&trial.engine, "first", |spec| ContainerSpec { drain, ..spec }).await.map_err(shown)?;
    let web = trial.project.container_name("web");
    let port = published(trial.engine.container(&web).await?.as_slice()).into_iter().next().ok_or("Docker published no port")?;
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?;
    echoed(&mut client).await?;
    let filters = HashMap::from([("event".to_owned(), vec!["rename".to_owned()]), ("label".to_owned(), vec![format!("{}={}", trial.project.namespace.key(Label::Project), trial.project)])]);
    let mut renames = trial.engine.api().events(Some(EventsOptions { filters: Some(filters), ..EventsOptions::default() }));
    let using = async {
        while renames.try_next().await?.and_then(|event| event.actor?.attributes?.remove("name")).ok_or("Docker ended its events")? != web {}
        echoed(&mut client).await?;
        Outcome::Ok((!closes).then_some(client))
    };
    let (replaced, used) = timeout(ENDING * 4, async { tokio::join!(trial.converge(&trial.engine, "second", identity), using) }).await?;
    replaced.map_err(shown)?;
    drop(used?);
    assert_eq!(trial.held().await?, trial.serving("second"));
    Ok(())
}
